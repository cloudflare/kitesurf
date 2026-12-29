// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { readPeakRssBytes, startNativeVm } from "./vm.mjs";

const binary = resolve(process.argv[2]);

function tempDir() {
  return mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "wind-vm-"));
}

test("accumulates step nanoseconds across requests and merges JSON prints", () => {
  const dir = tempDir();
  const vm = startNativeVm(binary, dir);
  try {
    vm.resetStepNs();
    vm.run("__print(JSON.stringify({ a: 1 }))");
    vm.run("__print(JSON.stringify({ b: 2 }))");
    assert.deepEqual(vm.reports, { a: 1, b: 2 });
    assert.ok(vm.takeStepNs() > 0);
    vm.resetStepNs();
    vm.run("");
    assert.ok(vm.takeStepNs() > 0);
    vm.resetStepNs();
    assert.equal(vm.takeStepNs(), 0);
  } finally {
    vm.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("finish settles async promises and drains simulated timers", () => {
  const dir = tempDir();
  const vm = startNativeVm(binary, dir);
  try {
    vm.run(`
      var __timers = [];
      function setTimeout(callback, _delay, ...args) {
        __timers.push({ callback, args });
      }
      function __tick() {
        const timer = __timers.shift();
        if (timer) timer.callback(...timer.args);
        __print(JSON.stringify({ timers: __timers.length }));
      }
    `);
    vm.resetStepNs();
    vm.finish("new Promise((r) => setTimeout(() => { doneFlag = 7; r(); }, 0))");
    assert.equal(vm.reports.error, null);
    assert.equal(vm.reports.done, true);
    vm.run("__print(JSON.stringify({ doneFlag }))");
    assert.equal(vm.reports.doneFlag, 7);
    assert.ok(vm.takeStepNs() > 0);
  } finally {
    vm.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("surfaces uncaught exceptions and keeps session usable", () => {
  const dir = tempDir();
  const vm = startNativeVm(binary, dir);
  try {
    assert.throws(() => vm.run('throw new Error("bad")', "err.js"), /err\.js:.*Error: bad/);
    vm.run("__print(JSON.stringify({ ok: true }))");
    assert.equal(vm.reports.ok, true);
  } finally {
    vm.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

test("readPeakRssBytes reports a positive byte count on Linux before close", () => {
  const dir = tempDir();
  const vm = startNativeVm(binary, dir);
  try {
    const rss = readPeakRssBytes(vm.pid);
    if (process.platform === "linux") {
      assert.ok(Number.isInteger(rss) && rss > 0 && rss % 1024 === 0);
    }
  } finally {
    vm.close();
    rmSync(dir, { recursive: true, force: true });
  }
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";
import { readPeakRssBytes, startNativeVm } from "./vm.mjs";

const binary = resolve(process.argv[2]);
const v8Script = join(import.meta.dirname, "v8.mjs");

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

test("v8 host speaks the native protocol, exposes host globals and recovers from errors", () => {
  const dir = tempDir();
  mkdirSync(join(dir, "sub"));
  writeFileSync(join(dir, "sub/hello.txt"), "hello café");
  writeFileSync(join(dir, "sub/raw.bin"), Buffer.from([0, 1, 128, 255]));
  const vm = startNativeVm(process.execPath, dir, ["--jitless", v8Script]);
  try {
    vm.run(
      '__print(JSON.stringify({ text: __readText("sub/hello.txt"), bytes: Array.from(__readBytes("sub/raw.bin"), (c) => c.charCodeAt(0)), monotonic: (() => { const a = __now(); const b = __now(); return Number.isFinite(a) && a >= 0 && b >= a; })() }))',
    );
    assert.equal(vm.reports.text, "hello café");
    assert.deepEqual(vm.reports.bytes, [0, 1, 128, 255]);
    assert.equal(vm.reports.monotonic, true);
    vm.run("const __now = () => 99; __print(JSON.stringify({ shadowed: __now() }))");
    assert.equal(vm.reports.shadowed, 99);
    vm.run(
      'try { __readText("missing.txt"); } catch (e) { __print(JSON.stringify({ caught: true })); }',
    );
    assert.equal(vm.reports.caught, true);
    assert.throws(() => vm.run('throw new Error("bad")', "err.js"), /err\.js:[\s\S]*Error: bad/);
    assert.throws(() => vm.run('throw "plain"', "str.js"), /str\.js:.*plain/);
    vm.resetStepNs();
    vm.run("");
    assert.ok(vm.takeStepNs() > 0);
    vm.run("__print(JSON.stringify({ after: true }))");
    assert.equal(vm.reports.after, true);
    vm.close();
  } finally {
    try {
      vm.close();
    } catch {}
    rmSync(dir, { recursive: true, force: true });
  }
});

test("v8 host drains microtasks and async loops inside the timed request", () => {
  const dir = tempDir();
  const vm = startNativeVm(process.execPath, dir, ["--jitless", v8Script]);
  try {
    vm.resetStepNs();
    vm.run(`(async function () {
      let sum = 0;
      for (let i = 0; i < 10000; i++) sum += await i;
      __print(JSON.stringify({ asyncSum: sum }));
    })()`);
    assert.equal(vm.reports.asyncSum, 49995000);
    assert.ok(vm.takeStepNs() > 500_000);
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
    vm.finish(`
      Promise.all([
        new Promise((resolve) => setTimeout(() => resolve(1), 0)),
        new Promise((resolve) => setTimeout(() => resolve(2), 0)),
      ]).then((values) => __print(JSON.stringify({ values })))
    `);
    assert.equal(vm.reports.done, true);
    assert.equal(vm.reports.error, null);
    assert.ok(vm.takeStepNs() > 0);
    vm.close();
  } finally {
    try {
      vm.close();
    } catch {}
    rmSync(dir, { recursive: true, force: true });
  }
});

test("v8 host reports its V8 version and rejects missing --jitless", () => {
  const version = spawnSync(process.execPath, ["--jitless", v8Script, "--version"], {
    encoding: "utf8",
  });
  assert.equal(version.status, 0);
  assert.equal(version.stdout.trim(), process.versions.v8);
  const missing = spawnSync(process.execPath, [v8Script, "--version"], { encoding: "utf8" });
  assert.notEqual(missing.status, 0);
  assert.match(missing.stderr, /--jitless/);
});

test("v8 host fails loudly on unhandled promise rejection", () => {
  const dir = tempDir();
  const vm = startNativeVm(process.execPath, dir, ["--jitless", v8Script]);
  try {
    vm.run('Promise.reject(new Error("unhandled boom"))');
    assert.throws(() => vm.close(), /native process exited/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

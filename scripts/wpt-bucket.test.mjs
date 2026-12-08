// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import { resolve } from "node:path";
import test from "node:test";

import {
  WPT_PORTS,
  WPT_SERVE_CONFIG,
  bucketOutcome,
  isAttemptComplete,
  isBucketComplete,
  watchServeExit,
} from "./wpt-bucket.mjs";

const LINUX_EPHEMERAL_MIN = 32_768;

test("WPT_SERVE_CONFIG assigns unique fixed non-ephemeral ports to every scheme", () => {
  const schemes = Object.entries(WPT_SERVE_CONFIG.ports);
  assert.deepEqual(
    schemes.map(([name]) => name),
    [
      "http",
      "http-local",
      "http-public",
      "https",
      "https-local",
      "https-public",
      "h2",
      "ws",
      "wss",
      "webtransport-h3",
      "websocket-h3",
    ],
  );

  const allPorts = schemes.flatMap(([, ports]) => ports);
  for (const port of allPorts) {
    assert.equal(typeof port, "number");
    assert.ok(Number.isInteger(port) && port >= 1024 && port < LINUX_EPHEMERAL_MIN);
  }
  assert.equal(new Set(allPorts).size, allPorts.length);
  assert.equal(WPT_PORTS.length, 11);
  assert.ok(WPT_PORTS.includes(8000));
  assert.ok(WPT_PORTS.includes(8443));
  assert.ok(WPT_PORTS.includes(9000));
});

test("bucketOutcome and isBucketComplete reject runs whose wpt serve exited", () => {
  const listed = ["/a.html", "/b.html"];
  const received = { "/a.html": { outcome: "PASS" }, "/b.html": { outcome: "ERROR" } };

  const clean = bucketOutcome({ code: 0, signal: null, finished: false, serveFailed: false });
  assert.deepEqual(clean, { code: 0, finished: false, serveFailed: false });
  assert.equal(isBucketComplete({ listed, received, ...clean }), true);

  const servedError = bucketOutcome({ code: 1, signal: null, finished: false, serveFailed: false });
  assert.equal(isBucketComplete({ listed, received, ...servedError }), true);

  const graceDone = bucketOutcome({ code: 2, signal: null, finished: true, serveFailed: false });
  assert.equal(isBucketComplete({ listed, received, ...graceDone }), true);

  const serveDied = bucketOutcome({ code: 0, signal: null, finished: true, serveFailed: true });
  assert.deepEqual(serveDied, { code: 2, finished: false, serveFailed: true });
  assert.equal(isBucketComplete({ listed, received, ...serveDied }), false);

  assert.equal(
    isBucketComplete({
      listed,
      received: { "/a.html": received["/a.html"] },
      code: 0,
      finished: false,
    }),
    false,
  );
  assert.equal(
    isBucketComplete({ listed: ["constructor"], received: {}, code: 0, finished: false }),
    false,
  );
  assert.equal(isBucketComplete({ listed, received, code: 2, finished: false }), false);
});

test("isAttemptComplete handles truncated results and serveFailed without throwing", () => {
  const dir = mkdtempSync(resolve(os.tmpdir(), "wpt-bucket-test-"));
  try {
    const tests = resolve(dir, "tests.json");
    const results = resolve(dir, "results.json");
    writeFileSync(tests, JSON.stringify(["/a.html", "/b.html"]));
    writeFileSync(results, '{"byFile":{"/a.html":{"outcome":"PASS"},"/b.html":{"outc');

    assert.equal(
      isAttemptComplete(
        { tests, outDir: dir },
        bucketOutcome({ code: 0, signal: null, finished: true, serveFailed: true }),
      ),
      false,
    );
    assert.equal(
      isAttemptComplete(
        { tests, outDir: dir },
        bucketOutcome({ code: 0, signal: null, finished: false, serveFailed: false }),
      ),
      false,
    );

    writeFileSync(
      results,
      JSON.stringify({
        byFile: { "/a.html": { outcome: "PASS" }, "/b.html": { outcome: "PASS" } },
      }),
    );
    assert.equal(
      isAttemptComplete(
        { tests, outDir: dir },
        bucketOutcome({ code: 0, signal: null, finished: false, serveFailed: false }),
      ),
      true,
    );
    assert.equal(
      isAttemptComplete(
        { tests, outDir: dir },
        bucketOutcome({ code: 0, signal: null, finished: false, serveFailed: true }),
      ),
      false,
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("watchServeExit reports already-exited and mid-run exits and stops after detach", async () => {
  const dead = Object.assign(new EventEmitter(), { exitCode: 1, signalCode: null });
  const deadCalls = [];
  const deadGuard = watchServeExit(dead, (code, signal) => deadCalls.push([code, signal]));
  assert.deepEqual(deadCalls, [[1, null]]);
  assert.equal(deadGuard.hasExited(), true);

  const shortLived = spawn(process.execPath, ["-e", "setTimeout(() => process.exit(3), 40)"]);
  const midRun = await new Promise((resolveDone) => {
    const guard = watchServeExit(shortLived, (code, signal) => {
      resolveDone({ code, signal, hasExited: guard.hasExited() });
    });
  });
  assert.deepEqual(midRun, { code: 3, signal: null, hasExited: true });

  const controlled = Object.assign(new EventEmitter(), { exitCode: null, signalCode: null });
  let fired = false;
  const guard = watchServeExit(controlled, () => {
    fired = true;
  });
  assert.equal(guard.hasExited(), false);
  guard.detach();
  controlled.emit("exit", 0, null);
  assert.equal(fired, false);
});

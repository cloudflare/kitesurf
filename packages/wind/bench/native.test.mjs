// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";

const binary = resolve(process.argv[2]);

function run(args, cwd) {
  return new Promise((resolve, reject) => {
    const child = spawn(binary, args, { cwd });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
    });
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", reject);
    child.on("close", (code) => resolve({ code, stdout, stderr }));
  });
}

function fixture() {
  const dir = mkdtempSync(join(tmpdir(), "wind-native-"));
  mkdirSync(join(dir, "sub"));
  writeFileSync(join(dir, "sub", "hello.txt"), "hello café");
  writeFileSync(join(dir, "sub", "raw.bin"), Buffer.from([0, 1, 128, 255]));
  writeFileSync(
    join(dir, "a.js"),
    [
      "var shared = 41;",
      "Promise.resolve().then(() => {",
      "  shared += 1;",
      '  __print("microtask:" + shared);',
      "});",
    ].join("\n"),
  );
  writeFileSync(
    join(dir, "b.js"),
    [
      '__print("shared:" + shared);',
      "const t0 = __now();",
      "const t1 = __now();",
      'if (!Number.isFinite(t0) || t0 < 0 || t1 < t0) throw new Error("bad now");',
      '__print("now:ok");',
      '__print(__readText("sub/hello.txt"));',
      'const bytes = __readBytes("sub/raw.bin");',
      "__print(Array.from(bytes, (c) => c.charCodeAt(0)).join(','));",
      'if (!(Date.now() > 1e12)) throw new Error("bad Date.now");',
      '__print("random:" + Math.random() + "," + Math.random());',
    ].join("\n"),
  );
  return dir;
}

test("file mode evaluates scripts in one realm, drains promises and exposes host globals", async () => {
  const dir = fixture();
  const first = await run(["a.js", "b.js"], dir);
  const second = await run(["a.js", "b.js"], dir);
  assert.equal(first.code, 0, first.stderr);
  assert.equal(second.code, 0, second.stderr);
  assert.equal(first.stdout, second.stdout);
  assert.match(first.stdout, /microtask:42/);
  assert.match(first.stdout, /shared:42/);
  assert.match(first.stdout, /hello café/);
  assert.match(first.stdout, /0,1,128,255/);
  assert.match(first.stdout, /now:ok/);
});

test("file mode prints ERROR and exits 1 on uncaught exception", async () => {
  const dir = fixture();
  writeFileSync(join(dir, "throw.js"), 'throw new TypeError("boom");\n');
  const result = await run(["throw.js"], dir);
  assert.equal(result.code, 1);
  assert.ok(result.stdout.startsWith("ERROR TypeError: boom"), result.stdout);
});

test("protocol mode frames prints, timings, errors, utf-8, empty scripts and survives errors", async () => {
  const dir = fixture();
  const child = spawn(binary, [], { cwd: dir });
  let pending = Buffer.alloc(0);
  const waiters = [];
  child.stdout.on("data", (chunk) => {
    pending = Buffer.concat([pending, chunk]);
    for (const wake of waiters.splice(0)) wake();
  });
  const readByte = async () => {
    for (;;) {
      if (pending.length > 0) {
        const byte = pending[0];
        pending = pending.subarray(1);
        return byte;
      }
      await new Promise((resolve) => waiters.push(resolve));
    }
  };
  const readLine = async () => {
    const bytes = [];
    for (;;) {
      const byte = await readByte();
      if (byte === 0x0a) break;
      bytes.push(byte);
    }
    return Buffer.from(bytes).toString("utf8");
  };
  const readExact = async (length) => {
    const bytes = [];
    for (let i = 0; i < length; i++) bytes.push(await readByte());
    return Buffer.from(bytes).toString("utf8");
  };
  const readAnswer = async () => {
    const prints = [];
    let status = "";
    let ns = 0;
    let error = "";
    for (;;) {
      const line = await readLine();
      if (line.startsWith("P ")) {
        const length = Number(line.slice(2));
        const text = await readExact(length);
        assert.equal(await readByte(), 0x0a);
        prints.push(text);
        continue;
      }
      const parts = line.split(" ");
      status = parts[0];
      ns = Number(parts[1]);
      if (status === "E") {
        const length = Number(parts[2]);
        error = await readExact(length);
        assert.equal(await readByte(), 0x0a);
      }
      break;
    }
    return { prints, status, ns, error };
  };
  const send = (url, source) => {
    const bytes = Buffer.byteLength(source, "utf8");
    child.stdin.write(`${bytes} ${url}\n${source}`);
  };

  send(
    "req1.js",
    '__print("first"); __print("a\\nb"); __print(""); var x = 10; ' +
      'Promise.resolve().then(() => { x += 5; __print("after:" + x); });',
  );
  const req1 = await readAnswer();
  assert.deepEqual(req1.prints, ["first", "a\nb", "", "after:15"]);
  assert.equal(req1.status, "D");
  assert.ok(Number.isInteger(req1.ns) && req1.ns >= 0);

  send("fail.js", '__print("before"); throw new Error("kaboom");');
  const req2 = await readAnswer();
  assert.deepEqual(req2.prints, ["before"]);
  assert.equal(req2.status, "E");
  assert.ok(Number.isInteger(req2.ns) && req2.ns >= 0);
  assert.match(req2.error, /Error: kaboom/);
  assert.match(req2.error, /fail\.js/);

  send(
    "after.js",
    '__print(x + ":" + __readText("sub/hello.txt") + ":" + ' +
      '__readBytes("sub/raw.bin").charCodeAt(3) + ":λ");',
  );
  const req3 = await readAnswer();
  assert.deepEqual(req3.prints, ["15:hello café:255:λ"]);
  assert.equal(req3.status, "D");
  assert.ok(Number.isInteger(req3.ns) && req3.ns >= 0);

  send("empty.js", "");
  const req4 = await readAnswer();
  assert.deepEqual(req4.prints, []);
  assert.equal(req4.status, "D");
  assert.ok(Number.isInteger(req4.ns) && req4.ns >= 0);

  send("catch.js", 'try { __readText("does-not-exist"); } catch (e) { __print("caught"); }');
  const req5 = await readAnswer();
  assert.deepEqual(req5.prints, ["caught"]);
  assert.equal(req5.status, "D");

  child.stdin.end();
  const code = await new Promise((resolve, reject) => {
    child.on("error", reject);
    child.on("close", resolve);
  });
  assert.equal(code, 0);
});

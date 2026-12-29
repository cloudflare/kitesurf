// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { test } from "node:test";

const [binaryPath, nmPath, objdumpPath] = process.argv.slice(2);
const binary = resolve(binaryPath);
const nm = resolve(nmPath);
const objdump = resolve(objdumpPath);

test("run_u32 duplicates the dispatch indirect jump into its handlers", () => {
  const symbols = execFileSync(nm, ["-S", "--defined-only", binary], { encoding: "utf8" });
  const symbol = symbols
    .split("\n")
    .find((line) => /run_u32$/.test(line.trim().split(/\s+/).at(-1) ?? ""));
  assert.ok(symbol, "run_u32 symbol missing");
  const [address, size] = symbol.trim().split(/\s+/);
  const start = BigInt(`0x${address}`);
  const stop = start + BigInt(`0x${size}`);
  const disassembly = execFileSync(
    objdump,
    [
      "-d",
      `--start-address=0x${start.toString(16)}`,
      `--stop-address=0x${stop.toString(16)}`,
      binary,
    ],
    { encoding: "utf8" },
  );
  const jumps = disassembly.match(/\bjmpq?\s+\*/g)?.length ?? 0;
  assert.ok(jumps >= 200, `expected duplicated dispatch indirect jumps, found ${jumps}`);
});

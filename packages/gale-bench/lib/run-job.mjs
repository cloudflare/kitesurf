// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Starts `lib/job.mjs` in a new process and returns its answer.

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

import { root } from "./files.mjs";

// workerd keeps compiled Wasm functions for all pages of a process, like Node here. It also checks
// every memory access of Wasm explicitly, where Node would let the hardware do it.
const NODE_FLAGS = ["--no-flush-liftoff-code"];
const EXPLICIT_CHECKS = "--disable-wasm-trap-handler";
const TIMEOUT_MS = 600_000;

/**
 * `hardware` leaves the bounds checks of Wasm to the hardware, which production does not.
 * @returns {any}
 */
export function runJob({ hardware = false, ...options }) {
  const folder = fs.mkdtempSync(path.join(process.env.TEST_TMPDIR ?? os.tmpdir(), "gale-"));
  const answer = path.join(folder, "answer.json");
  const flags = hardware ? NODE_FLAGS : [...NODE_FLAGS, EXPLICIT_CHECKS];
  const argv = [...flags, `${root}lib/job.mjs`, JSON.stringify({ ...options, answer })];
  const run = spawnSync(process.execPath, argv, {
    encoding: "utf8",
    timeout: TIMEOUT_MS,
  });
  if (run.status !== 0) {
    const what = `${options.job} ${options.workload ?? options.as}`;
    throw new Error(`${what} failed (${run.signal ?? run.status}): ${run.stderr.slice(-4000)}`);
  }
  const text = fs.readFileSync(answer, "utf8");
  fs.rmSync(folder, { recursive: true });
  return JSON.parse(text);
}

/** @returns {number} */
export const median = (list) => [...list].sort((a, b) => a - b)[list.length >> 1];
/** @returns {number} */
export const sum = (list) => list.reduce((total, value) => total + value, 0);

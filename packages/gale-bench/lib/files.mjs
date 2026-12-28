// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Where the benchmark finds its inputs. Large ones are built or fetched, not committed.

import fs from "node:fs";
import { fileURLToPath } from "node:url";

export const root = fileURLToPath(new URL("..", import.meta.url));

/** ENGINE, or what Bazel puts next to the benchmark. @returns {string} */
export function enginePath() {
  const path = process.env.ENGINE ?? `${root}dist/gale.wasm`;
  if (!fs.existsSync(path)) {
    throw new Error(`no engine at ${path}: run \`bazel run //packages/gale-bench:stage_engine\``);
  }
  return path;
}

/** @returns {string} */
export const read = (path) => fs.readFileSync(root + path, "utf8");

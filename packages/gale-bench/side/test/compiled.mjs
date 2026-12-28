// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A small script and Gale's code for it, for the tests.

import fs from "node:fs";
import { fileURLToPath } from "node:url";

import { enginePath } from "../../lib/files.mjs";
import { compileScript } from "../gale.mjs";

export const SCRIPT_FILE = fileURLToPath(new URL("script.js", import.meta.url));
export const SCRIPT = fs.readFileSync(SCRIPT_FILE, "utf8");

let code;

/** @returns {any} */
export function compiled() {
  code ??= compileScript(enginePath(), SCRIPT, 0);
  return code;
}

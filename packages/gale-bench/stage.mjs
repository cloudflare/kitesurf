// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Copies what Bazel built to dist/ in the source tree.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const from = path.join(path.dirname(fileURLToPath(import.meta.url)), "dist");
const to = path.join(process.env.BUILD_WORKSPACE_DIRECTORY, "packages/gale-bench/dist");
for (const folder of ["", "apps"]) {
  // `stage_engine` has no apps.
  if (!fs.existsSync(path.join(from, folder))) continue;
  fs.mkdirSync(path.join(to, folder), { recursive: true });
  for (const name of fs.readdirSync(path.join(from, folder))) {
    const source = path.join(from, folder, name);
    if (!fs.statSync(source).isFile()) continue;
    // Bazel's files are read-only, so replace the old copy instead of writing into it.
    fs.rmSync(path.join(to, folder, name), { force: true });
    fs.writeFileSync(path.join(to, folder, name), fs.readFileSync(source));
  }
}
console.log(`staged ${to}`);

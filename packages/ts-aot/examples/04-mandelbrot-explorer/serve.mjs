// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Serves Example 04 (Mandelbrot Explorer) over HTTP so you can open it in Chrome and
// interactively pan/zoom with side-by-side JS and Typed TS AOT WasmGC Web Workers.

import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { buildExample04 } from "./build.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "../../../..");
const LOCAL_DIST = path.join(HERE, "dist");
const BAZEL_DIST = path.join(REPO_ROOT, "bazel-bin/packages/ts-aot/mandelbrot-dist");
const PORT = Number(process.env.PORT ?? 4174);

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".wasm": "application/wasm",
  ".json": "application/json; charset=utf-8",
};

let distDir = process.env.DIST_DIR ? path.resolve(process.env.DIST_DIR) : LOCAL_DIST;
if (process.env.REBUILD === "1") {
  buildExample04(distDir);
} else if (!fs.existsSync(path.join(distDir, "index.html"))) {
  if (fs.existsSync(path.join(BAZEL_DIST, "index.html"))) {
    distDir = BAZEL_DIST;
  } else {
    buildExample04(distDir);
  }
}

const server = http.createServer((req, res) => {
  const reqPath = (req.url ?? "/").split("?", 1)[0];
  const rel = reqPath === "/" ? "index.html" : reqPath.replace(/^\/+/, "");
  const full = path.resolve(distDir, rel);
  if (!full.startsWith(distDir) || !fs.existsSync(full) || fs.statSync(full).isDirectory()) {
    res.writeHead(404, { "content-type": "text/plain; charset=utf-8" });
    res.end("Not found");
    return;
  }
  const ext = path.extname(full);
  res.writeHead(200, { "content-type": MIME[ext] ?? "application/octet-stream" });
  fs.createReadStream(full).pipe(res);
});

server.listen(PORT, "127.0.0.1", () => {
  console.log(`Serving Mandelbrot Explorer (${distDir}) at http://127.0.0.1:${PORT}/`);
  console.log("Open in Chrome to pan/zoom JS Worker vs Typed TS AOT WasmGC Worker side by side.");
});

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Bundles the apps: `node apps/build.mjs OUT_DIR`. TODOMVC and OCTANE are
// folders with the original sources.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { build } from "esbuild";

const here = path.dirname(fileURLToPath(import.meta.url));
const out = path.resolve(process.argv[2]);
const todomvc = path.resolve(process.env.TODOMVC);

fs.mkdirSync(out, { recursive: true });
for (const entry of ["todomvc.jsx", "marked.js", "lodash.js", "d3.js", "handlebars.js"]) {
  await build({
    absWorkingDir: here,
    entryPoints: [entry],
    outdir: out,
    bundle: true,
    format: "iife",
    minify: true,
    target: "es2022",
    jsx: "automatic",
    loader: { ".js": "jsx" },
    alias: { todomvc },
    nodePaths: [path.join(here, "../node_modules")],
    define: { "process.env.NODE_ENV": '"production"' },
    logLevel: "warning",
  });
}
const html = fs.readFileSync(path.join(todomvc, "public/index.html"), "utf8");
fs.writeFileSync(
  path.join(out, "todomvc.html"),
  html
    .replace("</head>", '<link rel="stylesheet" href="/todomvc.css"></head>')
    .replace("./base.js", "/todomvc.js"),
);

const octane = path.resolve(process.env.OCTANE);
const driver = fs.readFileSync(path.join(here, "octane.js"), "utf8");
for (const name of ["navier-stokes", "richards", "deltablue", "box2d"]) {
  const test = fs.readFileSync(path.join(octane, `${name}.js`), "utf8");
  fs.writeFileSync(path.join(out, `${name}.js`), `${driver}\n${test}`);
}

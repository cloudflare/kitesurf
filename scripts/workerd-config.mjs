// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Writes the Docker image's workerd config (//docker:workerd_config), which runs the engine dist
// on workerd alone, behind workerd's assets service, and env.sh, the vars' defaults for the entry
// point. Both come from the engine's wrangler.jsonc. `--root` is the image directory that holds
// dist/ and public/.

import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, relative, resolve } from "node:path";
import { pathToFileURL } from "node:url";

// The module types of packages/engine-server/server.mjs's ENGINE_RULES, by file name suffix.
const MODULE_TYPES = [
  [".wasm", "wasm"],
  [".glue.js", "text"],
  [".css", "text"],
  [".dat", "text"],
  [".woff2", "data"],
  [".bin", "data"],
];
// The top-level wrangler.jsonc keys that this config translates, and those that do not apply to
// the image: the bundle is already built, the image has no Cloudflare limits or observability,
// and it runs the top-level config, not an env.
const TRANSLATED = new Set([
  "compatibility_date",
  "compatibility_flags",
  "vars",
  "worker_loaders",
  "assets",
]);
const IGNORED = new Set(["$schema", "name", "main", "rules", "observability", "limits", "env"]);
// The `assets` keys that workerd's assets service takes as wrangler does (AssetsService in
// workerd.capnp), beside `binding` and `directory`, which this config translates itself.
const ASSET_KEYS = new Set(["html_handling", "not_found_handling", "run_worker_first"]);
// The vars that the image takes from env.local: the dev server's DevTools frontend pair.
const LOCAL_VARS = ["KITESURF_INSPECTOR_BASE_URL", "KITESURF_INSPECTOR_FALLBACK_URL"];
// The secret that wrangler.jsonc documents but cannot list among its vars.
const SECRETS = ["WEB_BOT_AUTH_JWK"];

const positional = process.argv.slice(2).filter((arg) => !arg.startsWith("--"));
const flag = (name) =>
  process.argv
    .slice(2)
    .filter((arg) => arg.startsWith(`--${name}=`))
    .map((arg) => arg.slice(name.length + 3));
const [dist, wranglerConfig, configOut, envOut] = positional;
const [root] = flag("root");
if (!dist || !wranglerConfig || !configOut || !envOut || !root) {
  console.error(
    "usage: node scripts/workerd-config.mjs <dist> <wrangler.jsonc> <config.capnp> " +
      "<env.sh> --root=<image dir> [--v8-flag=<flag>]...",
  );
  process.exit(2);
}

const fromEngine = createRequire(resolve(import.meta.dirname, "../packages/engine/package.json"));
const { experimental_readRawConfig } = await import(
  pathToFileURL(fromEngine.resolve("wrangler")).href
);
const { rawConfig: wrangler } = experimental_readRawConfig({ config: resolve(wranglerConfig) });
for (const key of Object.keys(wrangler)) {
  if (TRANSLATED.has(key) || IGNORED.has(key)) continue;
  throw new Error(
    `wrangler.jsonc sets ${key}, which the image's workerd config does not translate`,
  );
}
const assets = wrangler.assets ?? {};
for (const key of Object.keys(assets)) {
  if (key !== "binding" && key !== "directory" && !ASSET_KEYS.has(key)) {
    throw new Error(`assets.${key} is not translated`);
  }
}
if (typeof assets.binding !== "string" || typeof assets.directory !== "string") {
  throw new Error("assets needs a binding and a directory");
}
const loaders = (wrangler.worker_loaders ?? []).map((loader) => {
  const keys = Object.keys(loader);
  if (keys.length !== 1 || keys[0] !== "binding") {
    throw new Error(`worker_loaders sets ${JSON.stringify(loader)}; only binding is translated`);
  }
  return loader.binding;
});
const localVars = wrangler.env?.local?.vars ?? {};
const vars = { ...wrangler.vars };
for (const key of LOCAL_VARS) {
  if (typeof localVars[key] !== "string") throw new Error(`env.local.vars.${key} is not a string`);
  vars[key] = localVars[key];
}
for (const [key, value] of Object.entries(vars)) {
  if (typeof value !== "string") throw new Error(`vars.${key} is not a string`);
}
const publicDir = resolve(dirname(wranglerConfig), assets.directory);
const isFile = (path) => statSync(path, { throwIfNoEntry: false })?.isFile() === true;
/** The text of a control file in public/, which the assets service takes in its config. */
const controlFile = function (name) {
  const path = resolve(publicDir, name);
  return isFile(path) ? readFileSync(path, "utf8") : undefined;
};
const assetsConfig = {
  ...Object.fromEntries(Object.entries(assets).filter(([key]) => ASSET_KEYS.has(key))),
  headers: controlFile("_headers"),
  redirects: controlFile("_redirects"),
  ignore: controlFile(".assetsignore"),
};
/** Whether the assets service serves a path base from public/: a file, or unless `html_handling`
 * is "none" its `.html` or `index.html` form. */
const servesInspector = function (base) {
  if (!base.startsWith("/")) return false;
  const path = resolve(publicDir, `.${new URL(base, "http://public").pathname}`);
  const htmlForms = assets.html_handling === "none" ? [] : [`${path}.html`, `${path}/index.html`];
  return [path, ...htmlForms].some(isFile);
};
// With a fallback, the engine probes public/ once for a path base and keeps the answer, so one
// failed probe would send Chrome to the fallback until the container restarts. A base that the
// image serves needs neither: without a fallback, the engine uses the base and never probes.
if (servesInspector(vars.KITESURF_INSPECTOR_BASE_URL ?? "")) {
  vars.KITESURF_INSPECTOR_FALLBACK_URL = "";
}

const text = (value) => {
  if (!/^[\x20-\x7e]*$/.test(value)) throw new Error(`not printable ASCII: ${value}`);
  return JSON.stringify(value);
};
/** JSON with every non-ASCII UTF-16 unit escaped, so control files may hold any text. */
const asciiJson = (value) =>
  JSON.stringify(value).replace(
    /[^\x20-\x7e]/g,
    (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
const list = (items, indent) => items.map((item) => `\n${indent}${item},`).join("");

const files = [];
const walk = (dir) => {
  for (const item of readdirSync(dir, { withFileTypes: true })) {
    const full = resolve(dir, item.name);
    if (item.isDirectory()) walk(full);
    else files.push(relative(dist, full).replaceAll("\\", "/"));
  }
};
walk(resolve(dist));
files.sort();
if (!files.includes("index.js")) throw new Error(`${dist} has no index.js`);
const modules = [`(name = "index.js", esModule = embed "dist/index.js")`];
for (const name of files) {
  const type = MODULE_TYPES.find(([suffix]) => name.endsWith(suffix))?.[1];
  if (type) modules.push(`(name = ${text(name)}, ${type} = embed ${text(`dist/${name}`)})`);
}

const bindings = [
  ...[...Object.keys(vars), ...SECRETS].map(
    (name) => `(name = ${text(name)}, fromEnvironment = ${text(name)})`,
  ),
  ...loaders.map((name) => `(name = ${text(name)}, workerLoader = ())`),
  `(name = ${text(assets.binding)}, service = (name = "assets", entrypoint = "AssetWorker"))`,
];
// Native eval is an experimental flag that the engine grants its page isolates, which only an
// engine with `experimental` may do; KITESURF_NATIVE_EVAL decides at run time.
const compatibilityFlags = [...new Set([...(wrangler.compatibility_flags ?? []), "experimental"])];

const config = `# Generated by scripts/workerd-config.mjs (//docker:workerd_config). Do not edit.
using Workerd = import "/workerd/workerd.capnp";

const config :Workerd.Config = (
  services = [
    # Routes each request to public/ or the engine, as Cloudflare does for the assets config.
    (
      name = "assets",
      assets = (
        path = ${text(`${root}/public`)},
        config = ${text(asciiJson(assetsConfig))},
        userWorker = (name = "kitesurf"),
      ),
    ),
    (name = "kitesurf", worker = .engine),
    # Miniflare's outbound network: public and private addresses, as a local runtime reaches.
    (
      name = "internet",
      network = (allow = ["public", "private", "240.0.0.0/4"], tlsOptions = (trustBrowserCas = true)),
    ),
  ],
  sockets = [(name = "http", address = "*:8787", http = (), service = "assets")],
  v8Flags = [${flag("v8-flag").map(text).join(", ")}],
);

const engine :Workerd.Worker = (
  compatibilityDate = ${text(wrangler.compatibility_date)},
  compatibilityFlags = [${compatibilityFlags.map(text).join(", ")}],
  modules = [${list(modules, "    ")}
  ],
  bindings = [${list(bindings, "    ")}
  ],
);
`;

const quote = (value) => `'${value.replaceAll("'", `'\\''`)}'`;
const env = [
  "# Generated by scripts/workerd-config.mjs (//docker:workerd_config). Do not edit.",
  "# The engine vars' image defaults. A variable that is already set, even to '', keeps its value.",
  ...Object.entries(vars).map(
    ([name, value]) => `[ "\${${name}+set}" = set ] || ${name}=${quote(value)}; export ${name}`,
  ),
  "",
].join("\n");

writeFileSync(resolve(configOut), config);
writeFileSync(resolve(envOut), env);

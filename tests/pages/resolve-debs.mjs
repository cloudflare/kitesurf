// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const INDEX_URL = "https://deb.debian.org/debian/dists/trixie/main/binary-amd64/Packages.xz";
const SNAPSHOT_DATE = "20261228T000000Z";
const OUT = path.join(path.dirname(fileURLToPath(import.meta.url)), "chrome-debs.json");

const ROOT_PACKAGES = (
  "libglib2.0-0t64 libnspr4 libnss3 libatk1.0-0t64 libatk-bridge2.0-0t64 libatspi2.0-0t64 " +
  "libdbus-1-3 libx11-6 libxcomposite1 libxdamage1 libxext6 libxfixes3 libxrandr2 libgbm1 " +
  "libxcb1 libxkbcommon0 libasound2t64"
).split(" ");

// The worker image already ships the C runtime and C++ runtime.
const BASE_PACKAGES = new Set(["libc6", "libgcc-s1", "libstdc++6", "gcc-14-base"]);

// Packages without a library that headless Chrome loads. Mesa brings LLVM for GPU drivers only.
const DATA_PACKAGES = new Set(
  (
    "at-spi2-common debconf libasound2-data libdrm-common libsensors-config libx11-data " +
    "mesa-libgallium shared-mime-info xkb-data"
  ).split(" "),
);

function fetchIndex() {
  const script = `env -u SSL_CERT_FILE -u CURL_CA_BUNDLE curl -fsSL '${INDEX_URL}' | xz -d`;
  return execFileSync("sh", ["-c", script], { maxBuffer: 256 * 1024 * 1024, encoding: "utf8" });
}

function parseIndex(text) {
  const packages = new Map();
  for (const stanza of text.split("\n\n")) {
    if (!stanza.trim()) continue;
    const fields = {};
    for (const line of stanza.split("\n")) {
      if (line.startsWith(" ")) continue;
      const colon = line.indexOf(": ");
      if (colon > 0) fields[line.slice(0, colon)] = line.slice(colon + 2);
    }
    if (fields.Package) packages.set(fields.Package, fields);
  }
  return packages;
}

function firstAlternative(clause) {
  const first = clause.split("|")[0].trim();
  const match = first.match(/^[a-z0-9][a-z0-9+.-]*/);
  return match ? match[0] : "";
}

function dependencies(fields) {
  const text = `${fields["Pre-Depends"] ?? ""},${fields.Depends ?? ""}`;
  return text
    .split(",")
    .map(firstAlternative)
    .filter((name) => name !== "");
}

function resolve(packages) {
  const selected = new Map();
  const seen = new Set();
  const queue = [...ROOT_PACKAGES];
  while (queue.length > 0) {
    const name = queue.shift();
    if (seen.has(name)) continue;
    seen.add(name);
    if (BASE_PACKAGES.has(name) || DATA_PACKAGES.has(name)) continue;
    const fields = packages.get(name);
    if (fields === undefined) {
      throw new Error(`resolve-debs: ${name} is not in the trixie index`);
    }
    selected.set(name, fields);
    queue.push(...dependencies(fields));
  }
  return [...selected.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
}

function entry([name, fields]) {
  const file = fields.Filename;
  return {
    name,
    version: fields.Version,
    urls: [
      `https://deb.debian.org/debian/${file}`,
      `https://snapshot.debian.org/archive/debian/${SNAPSHOT_DATE}/${file}`,
    ],
    sha256: fields.SHA256,
  };
}

const entries = resolve(parseIndex(fetchIndex())).map(entry);
fs.writeFileSync(OUT, `${JSON.stringify(entries, null, 2)}\n`);
console.log(`wrote ${entries.length} packages to ${OUT}`);

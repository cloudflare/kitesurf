// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import crypto from "node:crypto";
import fs from "node:fs";
import zlib from "node:zlib";

/** @param {string} file @returns {object} */
export function readArchive(file) {
  return JSON.parse(zlib.gunzipSync(fs.readFileSync(file)).toString("utf8"));
}

/** @param {string} file @param {object} archive */
export function writeArchive(file, archive) {
  fs.writeFileSync(file, zlib.gzipSync(Buffer.from(JSON.stringify(archive))));
}

/** @param {string} url @returns {string} */
function stripFragment(url) {
  const i = url.indexOf("#");
  return i < 0 ? url : url.slice(0, i);
}

export class Replay {
  /** @param {object} archive */
  constructor(archive) {
    /** @type {string[]} */
    this.misses = [];
    this.groups = new Map();
    this.counters = new Map();
    for (const res of archive.responses || []) {
      const base = `${res.method} ${stripFragment(res.url)}`;
      const group = this.groups.get(base) || { byKey: new Map(), all: [] };
      this.groups.set(base, group);
      group.all.push(res);
      const key = String(res.postHash);
      if (!group.byKey.has(key)) group.byKey.set(key, []);
      group.byKey.get(key).push(res);
    }
  }

  /** @param {object[]} list @param {string} key @returns {object} */
  next(list, key) {
    const n = this.counters.get(key) || 0;
    this.counters.set(key, n + 1);
    return list[Math.min(n, list.length - 1)];
  }

  /** @param {{ method: string, url: string, postData?: string|null }} req @returns {object|null} */
  answer({ method, url, postData }) {
    const base = `${method} ${stripFragment(url)}`;
    const group = this.groups.get(base);
    if (!group) {
      this.misses.push(base);
      return null;
    }
    const hash =
      postData == null ? "null" : crypto.createHash("sha256").update(postData).digest("hex");
    const exact = group.byKey.get(hash);
    if (exact) return this.next(exact, `${base} ${hash}`);
    return this.next(group.all, `${base} *`);
  }
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Answers the engine's requests from the network once, and from memory after that. Recordings
// stay on the executor, because they contain content that belongs to other people.

import { Response } from "../engine-server/server.mjs";

const TIMEOUT_MS = 15_000;
const MAX_TOTAL_BYTES = 256 << 20;
// Node has decoded the body already, so these headers no longer describe it.
const STALE_HEADERS = /^(content-encoding|content-length|transfer-encoding|connection)$/i;

const exactKey = (method, url) => `${method} ${url}`;
/** Pages put times and random numbers in queries, so a replay also matches without the query. */
function looseKey(method, url) {
  const { origin, pathname } = new URL(url);
  return `${method} ${origin}${pathname}`;
}

export class Recording {
  #entries = new Map();
  #loose = new Map();
  #pending = 0;
  #lastActivity = performance.now();
  bytes = 0;
  misses = 0;
  replaying = false;

  /** @returns {number} */
  get requests() {
    return this.#entries.size;
  }

  /** How long no request has been running, in milliseconds. @returns {number} */
  get quietMs() {
    return this.#pending ? 0 : performance.now() - this.#lastActivity;
  }

  /** The outbound service of the engine. @param {Request} request @returns {Promise<Response>} */
  async answer(request) {
    this.#pending++;
    try {
      const { method, url } = request;
      const known =
        this.#entries.get(exactKey(method, url)) ?? this.#loose.get(looseKey(method, url));
      if (this.replaying) {
        if (!known) this.misses++;
        return this.#respond(known ?? { status: 404, headers: [], body: null });
      }
      return this.#respond(await this.#record(request));
    } finally {
      this.#pending--;
      this.#lastActivity = performance.now();
    }
  }

  async #record(request) {
    const { method, url } = request;
    let entry;
    try {
      const response = await fetch(url, {
        method,
        headers: [...request.headers].filter(([name]) => !/^(host|mf-|cf-)/i.test(name)),
        body: method === "GET" || method === "HEAD" ? undefined : await request.arrayBuffer(),
        redirect: "manual",
        signal: AbortSignal.timeout(TIMEOUT_MS),
      });
      const body = Buffer.from(await response.arrayBuffer());
      const headers = [...response.headers].filter(([name]) => !STALE_HEADERS.test(name));
      entry = { status: response.status, headers, body };
    } catch {
      entry = { status: 502, headers: [], body: null };
    }
    this.bytes += entry.body?.length ?? 0;
    if (this.bytes > MAX_TOTAL_BYTES) throw new Error("the recording is too large");
    this.#entries.set(exactKey(method, url), entry);
    if (entry.status < 400) this.#loose.set(looseKey(method, url), entry);
    return entry;
  }

  #respond({ status, headers, body }) {
    const empty = status === 204 || status === 205 || status === 304;
    return new Response(empty ? null : body, { status, headers });
  }
}

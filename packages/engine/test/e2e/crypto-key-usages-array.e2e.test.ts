// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// workerd requires keyUsages to be a real Array. Pages pass Sets and array-like
// objects; the shim must coerce them before forwarding.
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const html = `<script>
  (async function () {
    var out = { threw: null, extractable: null, type: null };
    try {
      var key = await crypto.subtle.generateKey(
        { name: "AES-GCM", length: 256 },
        true,
        new Set(["encrypt"]),
      );
      out.extractable = key.extractable;
      out.type = key.type;
    } catch (e) {
      out.threw = String((e && e.message) || e);
    }
    globalThis.__keyUsagesReport = JSON.stringify(out);
  })();
</script>`;

test("generateKey accepts a Set of key usages", async ({ page, cdpSession }) => {
  await setContent(page, html, { waitUntil: "domcontentloaded" });
  await page.waitForFunction(
    () => (globalThis as { __keyUsagesReport?: string }).__keyUsagesReport !== undefined,
    { timeout: 30_000 },
  );
  expect(await readJsonReport(cdpSession, "globalThis.__keyUsagesReport")).toEqual({
    threw: null,
    extractable: true,
    type: "secret",
  });
}, 60_000);

const RUN_KEYS = `(async () => {
  const subtle = crypto.subtle;
  const out = {};
  const run = async (name, work) => {
    try {
      out[name] = await work();
    } catch (e) {
      out[name] = e.name + ": " + e.message;
    }
  };
  const raw = new Uint8Array(16).fill(7);
  const hmac = { name: "HMAC", hash: "SHA-256" };
  await run("raw", async () => (await subtle.importKey("raw", raw, hmac, false, ["sign"])).usages);
  await run("jwk", async () => {
    const jwk = { kty: "oct", k: "BwcHBwcHBwcHBwcHBwcHBw", alg: "HS256", key_ops: ["sign"], ext: true };
    return (await subtle.importKey("jwk", jwk, hmac, true, ["sign"])).usages;
  });
  await run("derive", async () => {
    const base = await subtle.importKey("raw", raw, "PBKDF2", false, ["deriveKey"]);
    const how = { name: "PBKDF2", hash: "SHA-256", salt: raw, iterations: 1 };
    const aes = { name: "AES-GCM", length: 128 };
    return (await subtle.deriveKey(how, base, aes, false, ["encrypt"])).usages;
  });
  await run("unwrap", async () => {
    const kw = await subtle.importKey("raw", raw, "AES-KW", false, ["wrapKey", "unwrapKey"]);
    const key = await subtle.importKey("raw", raw, "AES-GCM", true, ["encrypt"]);
    const wrapped = await subtle.wrapKey("raw", key, kw, "AES-KW");
    return (await subtle.unwrapKey("raw", wrapped, kw, "AES-KW", "AES-GCM", true, ["encrypt"])).usages;
  });
  await run("missing", () => subtle.importKey("raw", raw, hmac, false));
  return JSON.stringify(out);
})()`;

test("keys take usages from an array of a script that Wind runs", async ({ page }) => {
  await setContent(page, "<body></body>", { waitUntil: "domcontentloaded" });
  const report = await page.evaluate(async (source) => String(await (0, eval)(source)), RUN_KEYS);
  expect(JSON.parse(report)).toEqual({
    raw: ["sign"],
    jwk: ["sign"],
    derive: ["encrypt"],
    unwrap: ["encrypt"],
    missing: expect.stringMatching(/^TypeError: /),
  });
}, 60_000);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Hermetic e2e coverage for Fetch WPT root-cause fixes: Request body override disturbance,
// worker blob URL registry, redirect Referrer-Policy per-hop evaluation, fetch SRI, and
// explicit { signal: null } detachment.

import { expect, test } from "./harness";

const PAGE = "https://ks.invalid/__fixtures/policy-doc.html";
const REDIRECT = "/__fixtures/cors-redirect";
const ECHO_HEADERS = "/__fixtures/echo-headers.json";
const ECHO_REQUEST = "/__fixtures/echo-request.json";
const CROSS_ORIGIN = "https://ks-other.invalid";
const CORS_ASSET = `${CROSS_ORIGIN}/__fixtures/cors-sheet-acao.css`;
const OPAQUE_ASSET = `${CROSS_ORIGIN}/__fixtures/no-acao-secret.json`;

async function sriDigest(
  algo: "SHA-256" | "SHA-384" | "SHA-512",
  payload: string,
): Promise<string> {
  const digest = await crypto.subtle.digest(algo, new TextEncoder().encode(payload));
  let bin = "";
  for (const byte of new Uint8Array(digest)) bin += String.fromCharCode(byte);
  return `${algo.toLowerCase().replace("-", "")}-${btoa(bin)}`;
}

test("new Request(input, { body }) does not disturb input", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const throwsName = (fn: () => unknown): string | null => {
      try {
        fn();
        return null;
      } catch (err) {
        return (err as Error).name;
      }
    };

    const source = new Request(location.href, { method: "POST", body: "original" });
    const replaced = new Request(source, { body: "replacement" });
    const sourceUsedAfterOverride = source.bodyUsed;
    const replacedText = await replaced.text();
    const sourceText = await source.text();
    const sourceUsedAfterRead = source.bodyUsed;

    // Negative controls: omitting init.body disturbs source, reusing a disturbed source without a
    // replacement body throws TypeError, and an invalid method leaves source undisturbed.
    const consumed = new Request(location.href, { method: "POST", body: "consumed" });
    const clonedFromInit = new Request(consumed);
    const consumedUsedAfterCopy = consumed.bodyUsed;
    const copiedText = await clonedFromInit.text();
    const reuseDisturbedErr = throwsName(() => new Request(consumed));
    const overrideDisturbed = new Request(consumed, { body: "fresh" });
    const overrideDisturbedText = await overrideDisturbed.text();

    const guarded = new Request(location.href, { method: "POST", body: "guarded" });
    const getWithBodyErr = throwsName(() => new Request(guarded, { method: "GET" }));
    const guardedUsedAfterErr = guarded.bodyUsed;

    return {
      sourceUsedAfterOverride,
      replacedText,
      sourceText,
      sourceUsedAfterRead,
      consumedUsedAfterCopy,
      copiedText,
      reuseDisturbedErr,
      overrideDisturbedText,
      getWithBodyErr,
      guardedUsedAfterErr,
    };
  });

  expect(actual).toEqual({
    sourceUsedAfterOverride: false,
    replacedText: "replacement",
    sourceText: "original",
    sourceUsedAfterRead: true,
    consumedUsedAfterCopy: true,
    copiedText: "consumed",
    reuseDisturbedErr: "TypeError",
    overrideDisturbedText: "fresh",
    getWithBodyErr: "TypeError",
    guardedUsedAfterErr: false,
  });
}, 60_000);

test("dedicated workers resolve and Range-slice URL.createObjectURL blobs", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const workerCode = `
      (async function () {
        var attempt = async function (run) {
          try {
            return { ok: true, value: await run(), error: null };
          } catch (err) {
            return { ok: false, value: null, error: err && err.name ? err.name : String(err) };
          }
        };
        var invalidArgErr = null;
        try {
          URL.createObjectURL({});
        } catch (err) {
          invalidArgErr = err.name;
        }
        var blob = new Blob(["0123456789"], { type: "text/plain" });
        var url = URL.createObjectURL(blob);
        var full = await fetch(url);
        var fullText = await full.text();
        var ranged = await fetch(url, { headers: { Range: "bytes=2-5" } });
        var rangedText = await ranged.text();
        var unsatisfiable = await attempt(function () {
          return fetch(url, { headers: { Range: "bytes=20-30" } });
        });
        URL.revokeObjectURL(url);
        var afterRevoke = await attempt(function () {
          return fetch(url);
        });
        postMessage({
          invalidArgErr: invalidArgErr,
          urlPrefix: url.startsWith("blob:" + location.origin + "/"),
          fullStatus: full.status,
          fullType: full.headers.get("content-type"),
          fullText: fullText,
          rangedStatus: ranged.status,
          rangedContentRange: ranged.headers.get("content-range"),
          rangedText: rangedText,
          unsatisfiableErr: unsatisfiable.error,
          afterRevokeErr: afterRevoke.error,
        });
      })();
    `;
    const workerUrl = URL.createObjectURL(new Blob([workerCode], { type: "text/javascript" }));
    const worker = new Worker(workerUrl);
    const result = await new Promise<unknown>((resolve, reject) => {
      worker.onmessage = (event) => resolve(event.data);
      worker.onerror = (event) => reject(new Error(event.message || "worker error"));
    });
    worker.terminate();
    URL.revokeObjectURL(workerUrl);
    return result;
  });

  expect(actual).toEqual({
    invalidArgErr: "TypeError",
    urlPrefix: true,
    fullStatus: 200,
    fullType: "text/plain",
    fullText: "0123456789",
    rangedStatus: 206,
    rangedContentRange: "bytes 2-5/10",
    rangedText: "2345",
    unsatisfiableErr: "TypeError",
    afterRevokeErr: "TypeError",
  });
}, 60_000);

test("redirect Referrer-Policy overrides apply per hop rather than retroactively", async ({
  page,
}) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(
    async ({ redirect, crossEcho }: { redirect: string; crossEcho: string }) => {
      const fetchReferer = async (
        initPolicy: ReferrerPolicy | null,
        redirectPolicy: string,
      ): Promise<string | null> => {
        const url = new URL(redirect, location.href);
        url.searchParams.set("to", crossEcho);
        if (redirectPolicy) url.searchParams.set("rp", redirectPolicy);
        const init: RequestInit = { redirect: "follow" };
        if (initPolicy !== null) init.referrerPolicy = initPolicy;
        const res = await fetch(url.href, init);
        const echoed = (await res.json()) as Record<string, string>;
        return echoed.referer ?? null;
      };

      return {
        // Same-origin hop 1 sends full URL; redirect sets unsafe-url for cross-origin hop 2.
        originWhenCrossToUnsafe: await fetchReferer("origin-when-cross-origin", "unsafe-url"),
        sameOriginToUnsafe: await fetchReferer("same-origin", "unsafe-url"),
        // Hop 1 already stripped to origin or omitted; hop 2 must not re-expand or revive it.
        originToUnsafe: await fetchReferer("origin", "unsafe-url"),
        noReferrerToUnsafe: await fetchReferer("no-referrer", "unsafe-url"),
        // Hop 1 sends full URL; redirect restricts cross-origin hop 2.
        unsafeToSameOrigin: await fetchReferer("unsafe-url", "same-origin"),
        unsafeToOrigin: await fetchReferer("unsafe-url", "origin"),
        // No explicit init policy: redirect Referrer-Policy still applies to hop 2.
        defaultToNoReferrer: await fetchReferer(null, "no-referrer"),
      };
    },
    { redirect: REDIRECT, crossEcho: `${CROSS_ORIGIN}${ECHO_HEADERS}` },
  );

  expect(actual).toEqual({
    originWhenCrossToUnsafe: PAGE,
    sameOriginToUnsafe: PAGE,
    originToUnsafe: "https://ks.invalid/",
    noReferrerToUnsafe: null,
    unsafeToSameOrigin: null,
    unsafeToOrigin: "https://ks.invalid/",
    defaultToNoReferrer: null,
  });
}, 60_000);

test("fetch enforces Subresource Integrity across response types", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const payloads = await page.evaluate(
    async ({ sameOriginUrl, corsUrl }: { sameOriginUrl: string; corsUrl: string }) => ({
      sameOriginText: await (await fetch(sameOriginUrl)).text(),
      corsText: await (await fetch(corsUrl)).text(),
    }),
    { sameOriginUrl: PAGE, corsUrl: CORS_ASSET },
  );

  const sha256 = await sriDigest("SHA-256", payloads.sameOriginText);
  const sha384 = await sriDigest("SHA-384", payloads.sameOriginText);
  const sha512 = await sriDigest("SHA-512", payloads.sameOriginText);
  const sha512Base64UrlNoPad = sha512.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const badSha256 = await sriDigest("SHA-256", "wrong-payload");
  const badSha512 = await sriDigest("SHA-512", "wrong-payload");
  const corsSha384 = await sriDigest("SHA-384", payloads.corsText);
  const dataSha256 = await sriDigest("SHA-256", "hello-sri");

  expect(sha256).toMatch(/^sha256-[A-Za-z0-9+/]+=*$/);
  expect(badSha256).not.toBe(sha256);

  const actual = await page.evaluate(
    async (args: {
      sameOriginUrl: string;
      corsUrl: string;
      opaqueUrl: string;
      sha256: string;
      sha384: string;
      sha512: string;
      sha512Base64UrlNoPad: string;
      badSha256: string;
      badSha512: string;
      corsSha384: string;
      dataSha256: string;
    }) => {
      interface AttemptResult {
        ok: boolean;
        status: number;
        type: string;
        len: number;
        error: string | null;
      }
      const attempt = async (input: string, init?: RequestInit): Promise<AttemptResult> => {
        try {
          const res = await fetch(input, init);
          const text = await res.text();
          return { ok: true, status: res.status, type: res.type, len: text.length, error: null };
        } catch (err) {
          return { ok: false, status: -1, type: "", len: -1, error: (err as Error).name };
        }
      };

      const dataUrl = "data:text/plain,hello-sri";
      const validRes = await fetch(args.sameOriginUrl, { integrity: args.sha256 });
      const immutableHeaderErr = (() => {
        try {
          validRes.headers.set("x-test", "1");
          return null;
        } catch (err) {
          return (err as Error).name;
        }
      })();
      await validRes.text();

      const validSha256 = await attempt(args.sameOriginUrl, { integrity: args.sha256 });
      const validBase64UrlNoPad = await attempt(args.sameOriginUrl, {
        integrity: args.sha512Base64UrlNoPad,
      });
      const invalidSha256 = await attempt(args.sameOriginUrl, { integrity: args.badSha256 });
      const strongerValid = await attempt(args.sameOriginUrl, {
        integrity: `${args.badSha256} ${args.sha384}`,
      });
      const strongerInvalid = await attempt(args.sameOriginUrl, {
        integrity: `${args.badSha512} ${args.sha384}`,
      });
      const sameStrength = await attempt(args.sameOriginUrl, {
        integrity: `${args.badSha512} ${args.sha512}`,
      });
      const unknownAlgo = await attempt(args.sameOriginUrl, { integrity: "sha1-not-supported" });
      const corsValid = await attempt(args.corsUrl, { integrity: args.corsSha384 });
      const corsInvalid = await attempt(args.corsUrl, { integrity: args.badSha512 });
      const opaqueEmpty = await attempt(args.opaqueUrl, { mode: "no-cors", integrity: "" });
      const opaqueWithIntegrity = await attempt(args.opaqueUrl, {
        mode: "no-cors",
        integrity: args.sha512,
      });
      const dataValid = await attempt(dataUrl, { integrity: args.dataSha256 });
      const dataInvalid = await attempt(dataUrl, { integrity: args.badSha256 });

      return {
        validSha256,
        validBase64UrlNoPad,
        invalidSha256: invalidSha256.error,
        strongerValidWins: strongerValid.ok,
        strongerInvalidWins: strongerInvalid.error,
        sameStrengthAnyMatches: sameStrength.ok,
        unknownAlgoIgnored: unknownAlgo.ok,
        immutableHeaderErr,
        corsValid: corsValid.ok,
        corsInvalid: corsInvalid.error,
        opaqueEmpty,
        opaqueWithIntegrity: opaqueWithIntegrity.error,
        dataValid: dataValid.ok,
        dataInvalid: dataInvalid.error,
      };
    },
    {
      sameOriginUrl: PAGE,
      corsUrl: CORS_ASSET,
      opaqueUrl: OPAQUE_ASSET,
      sha256,
      sha384,
      sha512,
      sha512Base64UrlNoPad,
      badSha256,
      badSha512,
      corsSha384,
      dataSha256,
    },
  );

  expect(actual.validSha256).toEqual({
    ok: true,
    status: 200,
    type: "basic",
    len: payloads.sameOriginText.length,
    error: null,
  });
  expect(actual.validBase64UrlNoPad.ok).toBe(true);
  expect(actual.validBase64UrlNoPad.len).toBe(payloads.sameOriginText.length);
  expect(actual.invalidSha256).toBe("TypeError");
  expect(actual.strongerValidWins).toBe(true);
  expect(actual.strongerInvalidWins).toBe("TypeError");
  expect(actual.sameStrengthAnyMatches).toBe(true);
  expect(actual.unknownAlgoIgnored).toBe(true);
  expect(actual.immutableHeaderErr).toBe("TypeError");
  expect(actual.corsValid).toBe(true);
  expect(actual.corsInvalid).toBe("TypeError");
  expect(actual.opaqueEmpty).toEqual({ ok: true, status: 0, type: "opaque", len: 0, error: null });
  expect(actual.opaqueWithIntegrity).toBe("TypeError");
  expect(actual.dataValid).toBe(true);
  expect(actual.dataInvalid).toBe("TypeError");
}, 60_000);

test("fetch(request, { signal: null }) detaches an aborted Request signal", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(
    async ({ echoRequest }: { echoRequest: string }) => {
      const controller = new AbortController();
      controller.abort("custom-abort-reason");

      const dataReq = new Request("data:text/plain,hello", { signal: controller.signal });
      let dataAbortedReason: unknown = null;
      try {
        await fetch(dataReq);
      } catch (err) {
        dataAbortedReason = err;
      }
      const dataDetached = await (await fetch(dataReq, { signal: null })).text();

      const postAbortedReq = new Request(echoRequest, {
        method: "POST",
        body: "payload",
        signal: controller.signal,
      });
      let postAbortedReason: unknown = null;
      try {
        await fetch(postAbortedReq);
      } catch (err) {
        postAbortedReason = err;
      }

      const postDetachedReq = new Request(echoRequest, {
        method: "POST",
        body: "payload",
        signal: controller.signal,
      });
      const postDetachedRes = await fetch(postDetachedReq, { signal: null });
      const postDetachedJson = (await postDetachedRes.json()) as { method: string; body: string };

      return {
        dataAbortedReason,
        dataDetached,
        postAbortedReason,
        postDetachedMethod: postDetachedJson.method,
        postDetachedBody: postDetachedJson.body,
      };
    },
    { echoRequest: ECHO_REQUEST },
  );

  expect(actual).toEqual({
    dataAbortedReason: "custom-abort-reason",
    dataDetached: "hello",
    postAbortedReason: "custom-abort-reason",
    postDetachedMethod: "POST",
    postDetachedBody: "payload",
  });
}, 60_000);

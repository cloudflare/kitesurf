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
  const actual = await page.evaluate(
    async ({
      sameOriginUrl,
      corsUrl,
      opaqueUrl,
    }: {
      sameOriginUrl: string;
      corsUrl: string;
      opaqueUrl: string;
    }) => {
      const toBase64 = (bytes: Uint8Array): string => {
        let bin = "";
        for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]!);
        return btoa(bin);
      };
      const digest = async (
        algo: "SHA-256" | "SHA-384" | "SHA-512",
        data: ArrayBuffer,
      ): Promise<string> => {
        const hash = new Uint8Array(await crypto.subtle.digest(algo, data));
        return `${algo.toLowerCase().replace("-", "")}-${toBase64(hash)}`;
      };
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
          return {
            ok: false,
            status: -1,
            type: "",
            len: -1,
            error: (err as Error).name,
          };
        }
      };

      const baseline = await (await fetch(sameOriginUrl)).arrayBuffer();
      const sha256 = await digest("SHA-256", baseline);
      const sha384 = await digest("SHA-384", baseline);
      const sha512 = await digest("SHA-512", baseline);
      const sha512Base64UrlNoPad = sha512
        .replace(/\+/g, "-")
        .replace(/\//g, "_")
        .replace(/=+$/, "");
      const wrongBytes = new TextEncoder().encode("wrong-payload").buffer;
      const badSha256 = await digest("SHA-256", wrongBytes);
      const badSha512 = await digest("SHA-512", wrongBytes);

      const corsBaseline = await (await fetch(corsUrl)).arrayBuffer();
      const corsSha384 = await digest("SHA-384", corsBaseline);

      const dataUrl = "data:text/plain,hello-sri";
      const dataSha256 = await digest("SHA-256", new TextEncoder().encode("hello-sri").buffer);

      const validRes = await fetch(sameOriginUrl, { integrity: sha256 });
      const immutableHeaderErr = (() => {
        try {
          validRes.headers.set("x-test", "1");
          return null;
        } catch (err) {
          return (err as Error).name;
        }
      })();

      return {
        validSha256: await attempt(sameOriginUrl, { integrity: sha256 }),
        validBase64UrlNoPad: await attempt(sameOriginUrl, { integrity: sha512Base64UrlNoPad }),
        invalidSha256: (await attempt(sameOriginUrl, { integrity: badSha256 })).error,
        strongerValidWins: (await attempt(sameOriginUrl, { integrity: `${badSha256} ${sha384}` }))
          .ok,
        strongerInvalidWins: (
          await attempt(sameOriginUrl, { integrity: `${badSha512} ${sha384}` })
        ).error,
        sameStrengthAnyMatches: (
          await attempt(sameOriginUrl, { integrity: `${badSha512} ${sha512}` })
        ).ok,
        unknownAlgoIgnored: (await attempt(sameOriginUrl, { integrity: "sha1-not-supported" })).ok,
        immutableHeaderErr,
        corsValid: (await attempt(corsUrl, { integrity: corsSha384 })).ok,
        corsInvalid: (await attempt(corsUrl, { integrity: badSha512 })).error,
        opaqueEmpty: await attempt(opaqueUrl, { mode: "no-cors", integrity: "" }),
        opaqueWithIntegrity: (
          await attempt(opaqueUrl, { mode: "no-cors", integrity: sha512 })
        ).error,
        dataValid: (await attempt(dataUrl, { integrity: dataSha256 })).ok,
        dataInvalid: (await attempt(dataUrl, { integrity: badSha256 })).error,
        expectedLen: baseline.byteLength,
      };
    },
    { sameOriginUrl: PAGE, corsUrl: CORS_ASSET, opaqueUrl: OPAQUE_ASSET },
  );

  expect(actual.validSha256).toEqual({
    ok: true,
    status: 200,
    type: "basic",
    len: actual.expectedLen,
    error: null,
  });
  expect(actual.validBase64UrlNoPad.ok).toBe(true);
  expect(actual.validBase64UrlNoPad.len).toBe(actual.expectedLen);
  expect(actual.invalidSha256).toBe("TypeError");
  expect(actual.strongerValidWins).toBe(true);
  expect(actual.strongerInvalidWins).toBe("TypeError");
  expect(actual.sameStrengthAnyMatches).toBe(true);
  expect(actual.unknownAlgoIgnored).toBe(true);
  expect(actual.immutableHeaderErr).toBe("TypeError");
  expect(actual.corsValid).toBe(true);
  expect(actual.corsInvalid).toBe("TypeError");
  expect(actual.opaqueEmpty).toEqual({
    ok: true,
    status: 0,
    type: "opaque",
    len: 0,
    error: null,
  });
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
      const postDetachedJson = (await postDetachedRes.json()) as {
        method: string;
        body: string;
      };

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

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fetch API: blob: URL responses and their Range handling.

import { expect, test } from "./harness";

const PAGE = "https://ks.invalid/__fixtures/policy-doc.html";

test("blob: URLs resolve to a basic response with type, length, and GET-only access", async ({
  page,
}) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const attemptLocal = async <T>(run: () => Promise<T>) => {
      try {
        return { value: await run(), error: null };
      } catch (error) {
        return { value: null, error: (error as Error).name };
      }
    };
    const blob = new Blob(["blob body"], { type: "text/plain" });
    const url = URL.createObjectURL(blob);
    const response = await fetch(url);
    const text = await response.text();
    const post = await attemptLocal(() => fetch(url, { method: "POST" }));
    const empty = new Blob([]);
    const emptyUrl = URL.createObjectURL(empty);
    const emptyResponse = await fetch(emptyUrl);
    URL.revokeObjectURL(emptyUrl);
    const revoked = await attemptLocal(() => fetch(emptyUrl));

    // A satisfiable Range yields a 206 partial response, while an unsatisfiable one is a
    // network error (TypeError) rather than a 200 carrying the whole body.
    const ranged = await fetch(url, { headers: { Range: "bytes=0-3" } });
    const unsatisfiable = await attemptLocal(() =>
      fetch(url, { headers: { Range: "bytes=100-200" } }),
    );

    return {
      type: response.type,
      status: response.status,
      contentType: response.headers.get("content-type"),
      contentLength: response.headers.get("content-length"),
      text,
      post: post.error,
      emptyContentType: emptyResponse.headers.get("content-type"),
      emptyContentLength: emptyResponse.headers.get("content-length"),
      emptyText: await emptyResponse.text(),
      revoked: revoked.error,
      rangedStatus: ranged.status,
      rangedContentRange: ranged.headers.get("content-range"),
      rangedText: await ranged.text(),
      unsatisfiable: unsatisfiable.error,
    };
  });

  expect(actual).toEqual({
    type: "basic",
    status: 200,
    contentType: "text/plain",
    contentLength: "9",
    text: "blob body",
    post: "TypeError",
    emptyContentType: "",
    emptyContentLength: "0",
    emptyText: "",
    revoked: "TypeError",
    rangedStatus: 206,
    rangedContentRange: "bytes 0-3/9",
    rangedText: "blob",
    unsatisfiable: "TypeError",
  });
}, 60_000);

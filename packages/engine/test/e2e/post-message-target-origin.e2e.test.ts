// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// window.postMessage's options dictionary and targetOrigin validation.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("postMessage accepts an options dictionary and validates targetOrigin", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body>
      <iframe id="same" srcdoc="<body></body>"></iframe>
      <iframe id="cross" src="https://ks-other.invalid/__fixtures/policy-doc.html?body=hi"></iframe>
    </body>`,
  );

  const result = await page.evaluate(() => {
    const childOrigin = "https://ks-other.invalid";
    const frameOf = (iframe: HTMLIFrameElement): Window => {
      if (!iframe.contentWindow) throw new Error("frame window missing");
      return iframe.contentWindow;
    };
    const same = frameOf(document.getElementById("same") as HTMLIFrameElement);
    const cross = frameOf(document.getElementById("cross") as HTMLIFrameElement);
    const errors: Record<string, string> = {};
    const attempt = (name: string, run: () => void): void => {
      try {
        run();
        errors[name] = "none";
      } catch (error) {
        errors[name] = (error as Error).name;
      }
    };

    attempt("dictionary", () => same.postMessage({ n: 1 }, { targetOrigin: "/" }));
    attempt("dictionaryDefault", () => same.postMessage({ n: 2 }, { transfer: [] }));
    attempt("wildcard", () => same.postMessage("x", "*"));
    attempt("relative", () => same.postMessage("x", "/"));
    attempt("invalid", () => same.postMessage("x", "invalid"));
    attempt("empty", () => same.postMessage("x", ""));
    attempt("javascript", () => same.postMessage("x", "javascript:void(0)"));
    // A srcdoc child inherits this origin, so a different tuple is dropped before the
    // message is serialized: an uncloneable payload must not throw.
    attempt("srcdocMismatch", () =>
      same.postMessage({ fn: () => {} }, "https://elsewhere.invalid"),
    );
    // The cross-origin child's committed origin is its own URL.
    attempt("crossMismatch", () =>
      cross.postMessage({ fn: () => {} }, "https://elsewhere.invalid"),
    );
    attempt("crossMatch", () => cross.postMessage("ok", childOrigin));
    attempt("crossPathMatch", () => cross.postMessage("ok", `${childOrigin}/deep/path`));
    return errors;
  });

  expect(result).toEqual({
    dictionary: "none",
    dictionaryDefault: "none",
    wildcard: "none",
    relative: "none",
    invalid: "SyntaxError",
    empty: "SyntaxError",
    javascript: "SyntaxError",
    srcdocMismatch: "none",
    crossMismatch: "none",
    crossMatch: "none",
    crossPathMatch: "none",
  });
}, 120_000);

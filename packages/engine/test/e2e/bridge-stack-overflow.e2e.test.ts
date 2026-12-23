// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// V8 does not let wasm catch its stack overflow error, so a page function that recurses without end
// ended the whole page when a script in Wind called it. The script must get a RangeError.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("a script in Wind can catch the stack overflow of a function in V8", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><body><script>
      window.endless = function (n) { return endless(n + 1) + 1; };
      window.host = {
        get endless() { return window.endless(0); },
        set endless(v) { window.endless(v); },
        toString: function () { return window.endless(0); },
      };
      window.trapped = new Proxy({}, { has: function () { return window.endless(0); } });
    </script></body>`,
  );
  const result = await page.evaluate(() => {
    const attempt = (run: () => unknown): string => {
      try {
        return String(run());
      } catch (error) {
        return `${error instanceof RangeError} ${String(error)}`;
      }
    };
    const page = globalThis as unknown as Record<string, (n: number) => unknown>;
    const host = page.host as unknown as { endless: unknown };
    return [
      attempt(() => page.endless?.(0)),
      attempt(() => new (page.endless as unknown as new (n: number) => object)(0)),
      attempt(() => host.endless),
      attempt(() => {
        host.endless = 1;
      }),
      attempt(() => "x" in (page.trapped as unknown as object)),
      attempt(() => `${host as unknown as string}`),
      attempt(() => [3, 1, 2].sort(() => page.endless?.(0) as number)),
    ];
  });
  expect(result).toEqual(Array(7).fill("true RangeError: Maximum call stack size exceeded"));
  expect(await page.evaluate(() => [1, 2].map((n) => n * 2).join())).toBe("2,4");
}, 60_000);

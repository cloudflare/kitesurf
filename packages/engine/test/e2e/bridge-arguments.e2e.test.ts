// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What a host function receives when Wind passes it a list or a callable Proxy.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("URLSearchParams reads a list of pairs like a browser", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      const read = (init) => {
        try { return new URLSearchParams(init).toString(); } catch (error) { return error.name; }
      };
      const own = [["a", "1"]];
      own[Symbol.iterator] = function* () { yield ["own", "2"]; };
      const seen = [];
      const item = { toString() { seen.push("read"); return "object"; } };
      window.results = [
        read([["format", "webp"], ["width", 2400], ["on", true], ["none", null]]),
        read([]), read([["a"]]), read(["ab"]), read([["k", item]]), read(own),
        read([new Set(["set", "3"])]), read({ x: 1 }), read("q=1"), read([["s", Symbol()]]),
        read([["\u00e9", "\ud83d\ude00"]]), read([["a", ["b", "c"]]]),
      ];
      const list = [["a", "1"]];
      const params = new URLSearchParams(list);
      list[0][1] = "2";
      window.results.push(params.get("a"), seen.length);
    </script>`,
  );
  expect(await page.evaluate("window.results")).toEqual([
    "format=webp&width=2400&on=true&none=null",
    "",
    "TypeError",
    "TypeError",
    "k=object",
    "own=2",
    "set=3",
    "x=1",
    "q=1",
    "TypeError",
    "%C3%A9=%F0%9F%98%80",
    "a=b%2Cc",
    "1",
    1,
  ]);
}, 60_000);

test("a Proxy around a function stays callable on the window", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      const calls = [];
      window.open = new Proxy(window.open, {
        apply: (target, self, args) => { calls.push(args.join()); return "opened"; },
      });
      class Base { constructor(value) { this.value = value; } }
      window.Made = new Proxy(Base, {});
      window.results = [
        typeof window.open, window.open.apply(window, ["a", "b"]), window.open.call(window, "c"),
        window.open("d"), new window.Made(5).value, typeof new Proxy({}, {}), calls.join("|"),
      ].join();
    </script>`,
  );
  expect(await page.evaluate("window.results")).toBe(
    "function,opened,opened,opened,5,object,a,b|c|d",
  );
}, 60_000);

test("V8 receives its own constructors for those of Wind", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      const own = { Object, Array, Error, TypeError, URIError };
      window.isOwn = (name, value) => own[name] === value;
    </script>`,
  );
  const results = await page.evaluate(`[
    isOwn("Object", Object), isOwn("Array", Array), isOwn("Error", Error),
    isOwn("TypeError", TypeError), isOwn("URIError", URIError), isOwn("Array", Object),
  ]`);
  expect(results).toEqual([true, true, true, true, true, false]);
}, 60_000);

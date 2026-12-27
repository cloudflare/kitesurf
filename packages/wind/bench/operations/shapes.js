// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const kinds = 16;
  const many = Array.from({ length: kinds }, (_, k) => {
    const o = {};
    for (let n = 0; n < k; n++) o["p" + n] = n;
    o.id = k;
    o.type = "t" + k;
    return o;
  });
  const classes = Array.from({ length: 8 }, (_, k) =>
    new Function(
      "return class C" +
        k +
        " { constructor() { this.a" +
        k +
        " = 1; } size() { return " +
        k +
        "; } }",
    )(),
  );
  const things = classes.map((C) => new C());
  const mixed = [1, "two", null, undefined, true, 4.5, [1], { a: 1 }];
  const table = {};
  for (let k = 0; k < 200; k++) table["row" + k] = k;
  const rowNames = Object.keys(table);
  return {
    shapes__read_16_kinds: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = many[i & 15].id;
        }
        return r;
      };
    })(),
    shapes__write_16_kinds: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          many[i & 15].id = i;
        }
        return r;
      };
    })(),
    shapes__method_8_classes: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = things[i & 7].size();
        }
        return r;
      };
    })(),
    shapes__missing_property: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = many[i & 15].nothing;
        }
        return r;
      };
    })(),
    shapes__typeof_mixed: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = typeof mixed[i & 7];
        }
        return r;
      };
    })(),
    shapes__truthy_mixed: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = mixed[i & 7] ? 1 : 0;
        }
        return r;
      };
    })(),
    shapes__loose_null_check: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = mixed[i & 7] == null;
        }
        return r;
      };
    })(),
    shapes__to_string_mixed: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = "" + mixed[i & 7];
        }
        return r;
      };
    })(),
    shapes__large_table_read: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = table[rowNames[i % 200]];
        }
        return r;
      };
    })(),
    shapes__large_table_write: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          table[rowNames[i % 200]] = i;
        }
        return r;
      };
    })(),
    shapes__large_table_keys: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = Object.keys(table).length;
        }
        return r;
      };
    })(),
    shapes__array_of_mixed_push: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const a = [1];
          a.push("x");
          a.push({});
          a.push(1.5);
          r = a;
        }
        return r;
      };
    })(),
  };
})();

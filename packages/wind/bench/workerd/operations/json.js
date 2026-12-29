// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const record = {
    id: 7,
    name: "Ann Lee",
    tags: ["new", "sale"],
    price: 12.5,
    stock: { here: 3, there: 0 },
    active: true,
    note: null,
  };
  const list = Array.from({ length: 20 }, (_, i) => ({ ...record, id: i }));
  const small = JSON.stringify(record);
  const large = JSON.stringify(list);
  const escaped = JSON.stringify({ html: '<a href="/x">line\nnext</a>' });
  return {
    json__parse_small: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = JSON.parse(small);
        }
        return r;
      };
    })(),
    json__parse_list: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = JSON.parse(large);
        }
        return r;
      };
    })(),
    json__parse_escaped: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = JSON.parse(escaped);
        }
        return r;
      };
    })(),
    json__parse_reviver: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = JSON.parse(small, (k, v) => v);
        }
        return r;
      };
    })(),
    json__stringify_small: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = JSON.stringify(record);
        }
        return r;
      };
    })(),
    json__stringify_list: (() => {
      let r;
      return function (n) {
        const __c = n / 64;
        for (let i = 0; i < __c; i++) {
          r = JSON.stringify(list);
        }
        return r;
      };
    })(),
    json__stringify_pretty: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = JSON.stringify(record, null, 2);
        }
        return r;
      };
    })(),
    json__stringify_picked: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = JSON.stringify(record, ["id", "name"]);
        }
        return r;
      };
    })(),
    json__stringify_dates: (() => {
      let r;
      const d = new Date(0);
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = JSON.stringify({ at: d });
        }
        return r;
      };
    })(),
    json__clone: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = JSON.parse(JSON.stringify(record));
        }
        return r;
      };
    })(),
  };
})();

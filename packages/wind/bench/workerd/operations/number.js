// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const prices = [12.5, 1999.99, 0.1, 1234567.891];
  const when = new Date(Date.UTC(2024, 2, 15, 13, 45, 30));
  return {
    number__integer_add: (() => {
      let r;
      r = 0;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = (r + i) | 0;
        }
        return r;
      };
    })(),
    number__float_math: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = prices[i & 3] * 1.2 + 0.5;
        }
        return r;
      };
    })(),
    number__modulo: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = i % 7;
        }
        return r;
      };
    })(),
    number__divide_floor: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.floor(i / 3);
        }
        return r;
      };
    })(),
    number__bit_or_floor: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = (i / 3) | 0;
        }
        return r;
      };
    })(),
    number__compare: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = i > 5 && i < 500;
        }
        return r;
      };
    })(),
    number__Math_max_two: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.max(i & 7, 3);
        }
        return r;
      };
    })(),
    number__Math_max_spread: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.max(...prices);
        }
        return r;
      };
    })(),
    number__Math_min_max_clamp: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.min(100, Math.max(0, i));
        }
        return r;
      };
    })(),
    number__Math_round: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.round(prices[i & 3] * 100) / 100;
        }
        return r;
      };
    })(),
    number__Math_random: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.random();
        }
        return r;
      };
    })(),
    number__Math_sqrt_abs: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.sqrt(Math.abs(i - 10));
        }
        return r;
      };
    })(),
    number__toFixed: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = prices[i & 3].toFixed(2);
        }
        return r;
      };
    })(),
    number__toString: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = (i & 1023).toString();
        }
        return r;
      };
    })(),
    number__toString_float: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = String(prices[i & 3]);
        }
        return r;
      };
    })(),
    number__toString_hex: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = (i & 65535).toString(16);
        }
        return r;
      };
    })(),
    number__parseInt: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = parseInt("42px", 10);
        }
        return r;
      };
    })(),
    number__parseFloat: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = parseFloat("12.75em");
        }
        return r;
      };
    })(),
    number__Number: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Number("1234");
        }
        return r;
      };
    })(),
    number__unary_plus: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = +"12.5";
        }
        return r;
      };
    })(),
    number__isNaN: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = isNaN(i) || Number.isInteger(i);
        }
        return r;
      };
    })(),
    number__thousands: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = String((i & 1023) * 1234567).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
        }
        return r;
      };
    })(),
    number__Date_now: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Date.now();
        }
        return r;
      };
    })(),
    number__new_Date: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Date();
        }
        return r;
      };
    })(),
    number__new_Date_fields: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Date(2024, i % 12, 15);
        }
        return r;
      };
    })(),
    number__parse_iso_date: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Date.parse("2024-03-15T13:45:30Z");
        }
        return r;
      };
    })(),
    number__date_fields: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = when.getFullYear() * 10000 + when.getMonth() * 100 + when.getDate();
        }
        return r;
      };
    })(),
    number__date_to_iso: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = when.toISOString();
        }
        return r;
      };
    })(),
    number__date_compare: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = when - new Date(0) > 86400000;
        }
        return r;
      };
    })(),
    number__date_format: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [when.getDate(), when.getMonth() + 1]
            .map((n) => String(n).padStart(2, "0"))
            .join("/");
        }
        return r;
      };
    })(),
  };
})();

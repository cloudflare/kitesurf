// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const text = "The quick brown fox jumps over the lazy dog, then rests.";
  const path = "/products/shoes/running/index.html?color=red&size=42";
  const names = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"];
  const accented = "Crème brûlée à la carte — déjà vu";
  return {
    string__concat_two: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = names[i & 7] + "-suffix";
        }
        return r;
      };
    })(),
    string__concat_number: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = "row-" + (i & 1023);
        }
        return r;
      };
    })(),
    string__template: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = `<li class="${names[i & 7]}">${i & 255}</li>`;
        }
        return r;
      };
    })(),
    string__build_32: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = "";
          for (let k = 0; k < 32; k++) s += names[k & 7];
          r = s.length;
        }
        return r;
      };
    })(),
    string__charAt: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.charAt(i & 31);
        }
        return r;
      };
    })(),
    string__index: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text[i & 31];
        }
        return r;
      };
    })(),
    string__charCodeAt: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.charCodeAt(i & 31);
        }
        return r;
      };
    })(),
    string__walk_chars: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (let k = 0; k < text.length; k++) s += text.charCodeAt(k);
          r = s;
        }
        return r;
      };
    })(),
    string__for_of_chars: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const c of text) if (c === "o") s++;
          r = s;
        }
        return r;
      };
    })(),
    string__equal: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = names[i & 7] === "gamma";
        }
        return r;
      };
    })(),
    string__compare: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = names[i & 7] < names[(i + 1) & 7];
        }
        return r;
      };
    })(),
    string__localeCompare: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = names[i & 7].localeCompare(names[(i + 1) & 7]);
        }
        return r;
      };
    })(),
    string__indexOf: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.indexOf("lazy");
        }
        return r;
      };
    })(),
    string__includes: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.includes("rests");
        }
        return r;
      };
    })(),
    string__startsWith_endsWith: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = path.startsWith("/prod") && path.endsWith("42");
        }
        return r;
      };
    })(),
    string__slice: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.slice(4, 20);
        }
        return r;
      };
    })(),
    string__substring: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.substring(i & 15, 24);
        }
        return r;
      };
    })(),
    string__substr: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.substr(4, 8);
        }
        return r;
      };
    })(),
    string__split_space: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = text.split(" ");
        }
        return r;
      };
    })(),
    string__split_chars: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = text.split("");
        }
        return r;
      };
    })(),
    string__split_join: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = path.split("/").join(".");
        }
        return r;
      };
    })(),
    string__trim: (() => {
      let r;
      const padded = "   some value \n";
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = padded.trim();
        }
        return r;
      };
    })(),
    string__lower: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.toLowerCase();
        }
        return r;
      };
    })(),
    string__upper: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.toUpperCase();
        }
        return r;
      };
    })(),
    string__lower_not_ascii: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = accented.toLowerCase();
        }
        return r;
      };
    })(),
    string__replace_text: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.replace("fox", "cat");
        }
        return r;
      };
    })(),
    string__replaceAll_text: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = path.replaceAll("/", ":");
        }
        return r;
      };
    })(),
    string__padStart: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = String(i & 63).padStart(4, "0");
        }
        return r;
      };
    })(),
    string__repeat: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = "ab".repeat(16);
        }
        return r;
      };
    })(),
    string__fromCharCode: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = String.fromCharCode(65 + (i & 15));
        }
        return r;
      };
    })(),
    string__capitalize: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const w = names[i & 7];
          r = w.charAt(0).toUpperCase() + w.slice(1);
        }
        return r;
      };
    })(),
    string__encodeURIComponent: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = encodeURIComponent(text);
        }
        return r;
      };
    })(),
    string__decodeURIComponent: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = decodeURIComponent("a%20b%26c%3Dd");
        }
        return r;
      };
    })(),
    string__btoa_like_loop: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let h = 0;
          for (let k = 0; k < path.length; k++) h = (h * 31 + path.charCodeAt(k)) | 0;
          r = h;
        }
        return r;
      };
    })(),
  };
})();

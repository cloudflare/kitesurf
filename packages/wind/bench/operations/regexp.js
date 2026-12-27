// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const text = "Contact ann@example.com or +1 (555) 010-9999 before 2024-03-15.";
  const html = "<div class='a'>Hello <b>world</b> &amp; friends</div>";
  const slugs = ["Hello World", "Top 10 Shoes!", "a--b", "Crème brûlée"];
  return {
    regexp__test_simple: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = /world/.test(html);
        }
        return r;
      };
    })(),
    regexp__test_email: (() => {
      let r;
      const re = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = re.test("ann.lee@example.co.uk");
        }
        return r;
      };
    })(),
    regexp__test_digits: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = /^\d+$/.test("1234567");
        }
        return r;
      };
    })(),
    regexp__test_ignore_case: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = /WORLD/i.test(html);
        }
        return r;
      };
    })(),
    regexp__exec_groups: (() => {
      let r;
      const re = /(\d{4})-(\d{2})-(\d{2})/;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = re.exec(text);
        }
        return r;
      };
    })(),
    regexp__named_groups: (() => {
      let r;
      const re = /(?<year>\d{4})-(?<month>\d{2})/;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = text.match(re).groups.year;
        }
        return r;
      };
    })(),
    regexp__match_all_words: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = text.match(/\w+/g);
        }
        return r;
      };
    })(),
    regexp__matchAll: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = [...text.matchAll(/[a-z]+/g)].length;
        }
        return r;
      };
    })(),
    regexp__replace_spaces: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = text.replace(/\s+/g, " ");
        }
        return r;
      };
    })(),
    regexp__replace_function: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = text.replace(/[a-z]+/g, (w) => w[0]);
        }
        return r;
      };
    })(),
    regexp__replace_groups: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = text.replace(/(\d+)-(\d+)/g, "$2-$1");
        }
        return r;
      };
    })(),
    regexp__trim_regexp: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = "  value  ".replace(/^\s+|\s+$/g, "");
        }
        return r;
      };
    })(),
    regexp__split_regexp: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = text.split(/[ ,.]+/);
        }
        return r;
      };
    })(),
    regexp__slugify: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = slugs[i & 3]
            .toLowerCase()
            .replace(/[^a-z0-9]+/g, "-")
            .replace(/^-|-$/g, "");
        }
        return r;
      };
    })(),
    regexp__camel_case: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = "background-color-top".replace(/-([a-z])/g, (_, c) => c.toUpperCase());
        }
        return r;
      };
    })(),
    regexp__strip_tags: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = html.replace(/<[^>]*>/g, "");
        }
        return r;
      };
    })(),
    regexp__user_agent: (() => {
      let r;
      const ua =
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36";
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = /chrome|safari|firefox/i.test(ua);
        }
        return r;
      };
    })(),
    regexp__new_RegExp: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new RegExp("(^|\\s)" + slugs[i & 1] + "(\\s|$)");
        }
        return r;
      };
    })(),
  };
})();

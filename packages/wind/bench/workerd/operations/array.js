// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const nums = Array.from({ length: 32 }, (_, i) => (i * 7) % 31);
  const words = nums.map((n) => "item" + n);
  const rows = nums.map((n, i) => ({ id: i, name: "user " + n, age: n, active: n % 2 === 0 }));
  const nested = [[1, 2], [3, 4, 5], [], [6]];
  return {
    array__literal: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = [i, 2, 3, 4];
        }
        return r;
      };
    })(),
    array__literal_of_strings: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        }
        return r;
      };
    })(),
    array__lookup_in_local_list: (() => {
      let r;
      function month(n) {
        const names = [
          "Jan",
          "Feb",
          "Mar",
          "Apr",
          "May",
          "Jun",
          "Jul",
          "Aug",
          "Sep",
          "Oct",
          "Nov",
          "Dec",
        ];
        return names[n];
      }
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = month(i % 12);
        }
        return r;
      };
    })(),
    array__index_read: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = nums[i & 31];
        }
        return r;
      };
    })(),
    array__index_write: (() => {
      let r;
      const nums2 = nums.slice();
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          nums2[i & 31] = i;
        }
        return r;
      };
    })(),
    array__for_loop_sum: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (let k = 0; k < nums.length; k++) s += nums[k];
          r = s;
        }
        return r;
      };
    })(),
    array__push_8: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const a = [];
          for (let k = 0; k < 8; k++) a.push(k);
          r = a;
        }
        return r;
      };
    })(),
    array__push_pop: (() => {
      let r;
      const list = [1, 2, 3];
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          list.push(i);
          r = list.pop();
        }
        return r;
      };
    })(),
    array__shift_unshift: (() => {
      let r;
      const list = nums.slice();
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          list.unshift(list.shift());
          r = list;
        }
        return r;
      };
    })(),
    array__map: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = nums.map((n) => n * 2);
        }
        return r;
      };
    })(),
    array__map_to_record: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = rows.map((row) => ({ key: row.id, label: row.name }));
        }
        return r;
      };
    })(),
    array__filter: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = rows.filter((row) => row.active);
        }
        return r;
      };
    })(),
    array__reduce: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = nums.reduce((a, b) => a + b, 0);
        }
        return r;
      };
    })(),
    array__reduce_to_object: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = rows.reduce((all, row) => {
            all[row.name] = row;
            return all;
          }, {});
        }
        return r;
      };
    })(),
    array__forEach: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          rows.forEach((row) => {
            s += row.age;
          });
          r = s;
        }
        return r;
      };
    })(),
    array__filter_map_join: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = rows
            .filter((x) => x.active)
            .map((x) => x.name)
            .join(", ");
        }
        return r;
      };
    })(),
    array__find: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = rows.find((row) => row.id === 20);
        }
        return r;
      };
    })(),
    array__findIndex: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = rows.findIndex((row) => row.id === 20);
        }
        return r;
      };
    })(),
    array__some_every: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = nums.some((n) => n > 29) && nums.every((n) => n >= 0);
        }
        return r;
      };
    })(),
    array__includes_string: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = words.includes("item30");
        }
        return r;
      };
    })(),
    array__indexOf_number: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = nums.indexOf(30);
        }
        return r;
      };
    })(),
    array__slice: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = nums.slice(4, 20);
        }
        return r;
      };
    })(),
    array__splice: (() => {
      let r;
      const list = nums.slice();
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          list.splice(4, 1, i);
          r = list;
        }
        return r;
      };
    })(),
    array__concat: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = nums.concat(words);
        }
        return r;
      };
    })(),
    array__spread_copy: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...nums];
        }
        return r;
      };
    })(),
    array__spread_append: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...nums, i];
        }
        return r;
      };
    })(),
    array__join: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = words.join(",");
        }
        return r;
      };
    })(),
    array__reverse_copy: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = nums.slice().reverse();
        }
        return r;
      };
    })(),
    array__sort_numbers: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = nums.slice().sort((a, b) => a - b);
        }
        return r;
      };
    })(),
    array__sort_records: (() => {
      let r;
      return function (n) {
        const __c = n / 16;
        for (let i = 0; i < __c; i++) {
          r = rows.slice().sort((a, b) => a.name.localeCompare(b.name));
        }
        return r;
      };
    })(),
    array__sort_strings: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = words.slice().sort();
        }
        return r;
      };
    })(),
    array__flat: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = nested.flat();
        }
        return r;
      };
    })(),
    array__flatMap: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = nested.flatMap((x) => x);
        }
        return r;
      };
    })(),
    array__from_length: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from({ length: 16 }, (_, k) => k);
        }
        return r;
      };
    })(),
    array__fill: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Array(16).fill(0);
        }
        return r;
      };
    })(),
    array__isArray: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Array.isArray(i & 1 ? nums : rows[0]);
        }
        return r;
      };
    })(),
    array__at_last: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = nums.at(-1);
        }
        return r;
      };
    })(),
    array__unique: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = [...new Set(nums)];
        }
        return r;
      };
    })(),
    array__from_arguments: (() => {
      let r;
      function take() {
        return Array.prototype.slice.call(arguments, 1);
      }
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = take(1, 2, 3);
        }
        return r;
      };
    })(),
  };
})();

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Arrays as pages use them: small lists of numbers, strings and records.

setup(`
  const nums = Array.from({ length: 32 }, (_, i) => (i * 7) % 31);
  const words = nums.map((n) => "item" + n);
  const rows = nums.map((n, i) => ({ id: i, name: "user " + n, age: n, active: n % 2 === 0 }));
  const nested = [[1, 2], [3, 4, 5], [], [6]];`);

op("literal", `r = [i, 2, 3, 4];`);
op("literal of strings", `r = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];`);
op(
  "lookup in local list",
  `r = month(i % 12);`,
  `function month(n) { const names = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]; return names[n]; }`,
);
op("index read", `r = nums[i & 31];`);
op("index write", `nums2[i & 31] = i;`, `const nums2 = nums.slice()`);
op("for loop sum", `let s = 0; for (let k = 0; k < nums.length; k++) s += nums[k]; r = s;`);
op("push 8", `const a = []; for (let k = 0; k < 8; k++) a.push(k); r = a;`);
op("push pop", `list.push(i); r = list.pop();`, `const list = [1, 2, 3]`);
op("shift unshift", `list.unshift(list.shift()); r = list;`, `const list = nums.slice()`);
op("map", `r = nums.map((n) => n * 2);`);
op("map to record", `r = rows.map((row) => ({ key: row.id, label: row.name }));`);
op("filter", `r = rows.filter((row) => row.active);`);
op("reduce", `r = nums.reduce((a, b) => a + b, 0);`);
op("reduce to object", `r = rows.reduce((all, row) => { all[row.name] = row; return all; }, {});`);
op("forEach", `let s = 0; rows.forEach((row) => { s += row.age; }); r = s;`);
op("filter map join", `r = rows.filter((x) => x.active).map((x) => x.name).join(', ');`);
op("find", `r = rows.find((row) => row.id === 20);`);
op("findIndex", `r = rows.findIndex((row) => row.id === 20);`);
op("some every", `r = nums.some((n) => n > 29) && nums.every((n) => n >= 0);`);
op("includes string", `r = words.includes('item30');`);
op("indexOf number", `r = nums.indexOf(30);`);
op("slice", `r = nums.slice(4, 20);`);
op("splice", `list.splice(4, 1, i); r = list;`, `const list = nums.slice()`);
op("concat", `r = nums.concat(words);`);
op("spread copy", `r = [...nums];`);
op("spread append", `r = [...nums, i];`);
op("join", `r = words.join(',');`);
op("reverse copy", `r = nums.slice().reverse();`);
op("sort numbers", `r = nums.slice().sort((a, b) => a - b);`);
op("sort records", `r = rows.slice().sort((a, b) => a.name.localeCompare(b.name));`);
op("sort strings", `r = words.slice().sort();`);
op("flat", `r = nested.flat();`);
op("flatMap", `r = nested.flatMap((x) => x);`);
op("from length", `r = Array.from({ length: 16 }, (_, k) => k);`);
op("fill", `r = new Array(16).fill(0);`);
op("isArray", `r = Array.isArray(i & 1 ? nums : rows[0]);`);
op("at last", `r = nums.at(-1);`);
op("unique", `r = [...new Set(nums)];`);
op(
  "from arguments",
  `r = take(1, 2, 3);`,
  `function take() { return Array.prototype.slice.call(arguments, 1); }`,
);

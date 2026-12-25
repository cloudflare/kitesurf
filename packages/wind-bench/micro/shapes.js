// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// One line of code that sees many kinds of objects, as in shared library helpers.

setup(
  '\nconst kinds = 16; const many = Array.from({ length: kinds }, (_, k) => { const o = {}; for (let n = 0; n < k; n++) o["p" + n] = n; o.id = k; o.type = "t" + k; return o; });\nconst classes = Array.from({ length: 8 }, (_, k) => new Function("return class C" + k + " { constructor() { this.a" + k + " = 1; } size() { return " + k + "; } }")()); const things = classes.map((C) => new C());\nconst mixed = [1, "two", null, undefined, true, 4.5, [1], { a: 1 }];\nconst table = {}; for (let k = 0; k < 200; k++) table["row" + k] = k; const rowNames = Object.keys(table);',
);

op("read 16 kinds", "r = many[i & 15].id;");
op("write 16 kinds", "many[i & 15].id = i;");
op("method 8 classes", "r = things[i & 7].size();");
op("missing property", "r = many[i & 15].nothing;");
op("typeof mixed", "r = typeof mixed[i & 7];");
op("truthy mixed", "r = mixed[i & 7] ? 1 : 0;");
op("loose null check", "r = mixed[i & 7] == null;");
op("to string mixed", "r = '' + mixed[i & 7];");
op("large table read", "r = table[rowNames[i % 200]];");
op("large table write", "table[rowNames[i % 200]] = i;");
op("large table keys", "r = Object.keys(table).length;");
op("array of mixed push", "const a = [1]; a.push('x'); a.push({}); a.push(1.5); r = a;");

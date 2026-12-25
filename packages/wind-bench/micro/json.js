// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// JSON as it arrives from an API and goes to storage.

setup(`
  const record = { id: 7, name: "Ann Lee", tags: ["new", "sale"], price: 12.5, stock: { here: 3, there: 0 }, active: true, note: null };
  const list = Array.from({ length: 20 }, (_, i) => ({ ...record, id: i }));
  const small = JSON.stringify(record);
  const large = JSON.stringify(list);
  const escaped = JSON.stringify({ html: "<a href=\\"/x\\">line\\nnext</a>" });`);

op("parse small", `r = JSON.parse(small);`);
op("parse list", `r = JSON.parse(large);`);
op("parse escaped", `r = JSON.parse(escaped);`);
op("parse reviver", `r = JSON.parse(small, (k, v) => v);`);
op("stringify small", `r = JSON.stringify(record);`);
op("stringify list", `r = JSON.stringify(list);`);
op("stringify pretty", `r = JSON.stringify(record, null, 2);`);
op("stringify picked", `r = JSON.stringify(record, ['id', 'name']);`);
op("stringify dates", `r = JSON.stringify({ at: d });`, `const d = new Date(0)`);
op("clone", `r = JSON.parse(JSON.stringify(record));`);

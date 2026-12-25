// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Numbers, Math and dates.

setup(`
  const prices = [12.5, 1999.99, 0.1, 1234567.891];
  const when = new Date(Date.UTC(2024, 2, 15, 13, 45, 30));`);

op("integer add", `r = (r + i) | 0;`, `r = 0`);
op("float math", `r = prices[i & 3] * 1.2 + 0.5;`);
op("modulo", `r = i % 7;`);
op("divide floor", `r = Math.floor(i / 3);`);
op("bit or floor", `r = (i / 3) | 0;`);
op("compare", `r = i > 5 && i < 500;`);
op("Math.max two", `r = Math.max(i & 7, 3);`);
op("Math.max spread", `r = Math.max(...prices);`);
op("Math.min max clamp", `r = Math.min(100, Math.max(0, i));`);
op("Math.round", `r = Math.round(prices[i & 3] * 100) / 100;`);
op("Math.random", `r = Math.random();`);
op("Math.sqrt abs", `r = Math.sqrt(Math.abs(i - 10));`);
op("toFixed", `r = prices[i & 3].toFixed(2);`);
op("toString", `r = (i & 1023).toString();`);
op("toString float", `r = String(prices[i & 3]);`);
op("toString hex", `r = (i & 65535).toString(16);`);
op("parseInt", `r = parseInt('42px', 10);`);
op("parseFloat", `r = parseFloat('12.75em');`);
op("Number", `r = Number('1234');`);
op("unary plus", `r = +'12.5';`);
op("isNaN", `r = isNaN(i) || Number.isInteger(i);`);
op("thousands", `r = String((i & 1023) * 1234567).replace(/\\B(?=(\\d{3})+(?!\\d))/g, ',');`);
op("Date.now", `r = Date.now();`);
op("new Date", `r = new Date();`);
op("new Date fields", `r = new Date(2024, i % 12, 15);`);
op("parse iso date", `r = Date.parse('2024-03-15T13:45:30Z');`);
op("date fields", `r = when.getFullYear() * 10000 + when.getMonth() * 100 + when.getDate();`);
op("date to iso", `r = when.toISOString();`);
op("date compare", `r = when - new Date(0) > 86400000;`);
op(
  "date format",
  `r = [when.getDate(), when.getMonth() + 1].map((n) => String(n).padStart(2, '0')).join('/');`,
);

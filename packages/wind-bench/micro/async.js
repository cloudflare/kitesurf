// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Promises and async functions. Each operation waits for its result.

setup(`
  const ready = Promise.resolve(1);
  const step = async (x) => x + 1;`);

op("await value", `r = await i;`);
op("await promise", `r = await ready;`);
op("async call", `r = await step(i);`);
op(
  "async three deep",
  `r = await c(i);`,
  `const b = async (x) => (await step(x)) + 1; const c = async (x) => (await b(x)) + 1`,
);
op("then chain", `r = await ready.then((x) => x + 1).then((x) => x * 2);`);
op("new Promise", `r = await new Promise((resolve) => resolve(i));`);
op("Promise.all 4", `r = await Promise.all([step(1), step(2), step(3), step(4)]);`);
op("allSettled 4", `r = await Promise.allSettled([step(1), step(2), step(3), step(4)]);`);
op("race", `r = await Promise.race([ready, step(1)]);`);
op("reject catch", `r = await Promise.reject(i).catch((e) => e);`);
op(
  "async throw",
  `try { await fail(); } catch (e) { r = e; }`,
  `const fail = async () => { throw 1; }`,
);
op("finally", `r = await ready.finally(() => {});`);
op(
  "for await",
  `for await (const x of g()) r = x;`,
  `async function* g() { yield 1; yield 2; yield 3; }`,
);

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
const __now = () =>
  typeof performance !== "undefined" && performance.now ? performance.now() : Date.now();
const ready = Promise.resolve(1);
const step = async (x) => x + 1;
var cases = {
  async__await_value: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await i;
      }
      return r;
    };
  })(),
  async__await_promise: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await ready;
      }
      return r;
    };
  })(),
  async__async_call: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await step(i);
      }
      return r;
    };
  })(),
  async__async_three_deep: (() => {
    let r;
    const b = async (x) => (await step(x)) + 1;
    const c = async (x) => (await b(x)) + 1;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await c(i);
      }
      return r;
    };
  })(),
  async__then_chain: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await ready.then((x) => x + 1).then((x) => x * 2);
      }
      return r;
    };
  })(),
  async__new_Promise: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await new Promise((resolve) => resolve(i));
      }
      return r;
    };
  })(),
  async__Promise_all_4: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await Promise.all([step(1), step(2), step(3), step(4)]);
      }
      return r;
    };
  })(),
  async__allSettled_4: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await Promise.allSettled([step(1), step(2), step(3), step(4)]);
      }
      return r;
    };
  })(),
  async__race: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await Promise.race([ready, step(1)]);
      }
      return r;
    };
  })(),
  async__reject_catch: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await Promise.reject(i).catch((e) => e);
      }
      return r;
    };
  })(),
  async__async_throw: (() => {
    let r;
    const fail = async () => {
      throw 1;
    };
    return async function (n) {
      for (let i = 0; i < n; i++) {
        try {
          await fail();
        } catch (e) {
          r = e;
        }
      }
      return r;
    };
  })(),
  async__finally: (() => {
    let r;
    return async function (n) {
      for (let i = 0; i < n; i++) {
        r = await ready.finally(() => {});
      }
      return r;
    };
  })(),
  async__for_await: (() => {
    let r;
    async function* g() {
      yield 1;
      yield 2;
      yield 3;
    }
    return async function (n) {
      for (let i = 0; i < n; i++) {
        for await (const x of g()) r = x;
      }
      return r;
    };
  })(),
};
var counts = {
  async__await_value: 128000,
  async__await_promise: 128000,
  async__async_call: 128000,
  async__async_three_deep: 64000,
  async__then_chain: 128000,
  async__new_Promise: 128000,
  async__Promise_all_4: 64000,
  async__allSettled_4: 64000,
  async__race: 64000,
  async__reject_catch: 128000,
  async__async_throw: 128000,
  async__finally: 64000,
  async__for_await: 64000,
};

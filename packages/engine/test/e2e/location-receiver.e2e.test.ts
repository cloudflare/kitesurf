// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";

const FROM = "https://ks.invalid/__fixtures/events.html";
const TO = "https://ks.invalid/__fixtures/keyboard.html";
const ACCESSORS = [
  "href",
  "origin",
  "protocol",
  "host",
  "hostname",
  "port",
  "pathname",
  "search",
  "hash",
];
const METHODS = ["toString", "assign", "replace", "reload"];
const SETTERS = ["href", "pathname", "search", "hash"];
type LocationGlobal = typeof globalThis & { __test_realm?: string };

test("location members reject a wrong receiver before navigating", async ({ page }) => {
  await page.goto(FROM, { waitUntil: "domcontentloaded" });
  await page.evaluate(() => {
    (globalThis as LocationGlobal).__test_realm = "first";
  });
  const result = await page.evaluate(
    (input: { accessors: string[]; methods: string[]; setters: string[]; to: string }) => {
      const errors: string[] = [];
      const check = (label: string, call: () => unknown) => {
        try {
          call();
          errors.push(`${label}: no TypeError`);
        } catch (error) {
          const message = error instanceof TypeError ? error.message : String(error);
          if (message !== "Illegal invocation") errors.push(`${label}: ${message}`);
        }
      };
      for (const receiver of [{}, undefined]) {
        for (const name of input.accessors) {
          const get = Object.getOwnPropertyDescriptor(location, name)?.get;
          check(`${name} get`, () => {
            if (typeof get !== "function") throw new Error(`missing ${name} getter`);
            return Reflect.apply(get, receiver, []);
          });
        }
        for (const name of input.setters) {
          const set = Object.getOwnPropertyDescriptor(location, name)?.set;
          check(`${name} set`, () => {
            if (typeof set !== "function") throw new Error(`missing ${name} setter`);
            return Reflect.apply(set, receiver, [input.to]);
          });
        }
        for (const name of input.methods) {
          const fn = Reflect.get(location, name);
          const args = name === "toString" || name === "reload" ? [] : [input.to];
          check(name, () => {
            if (typeof fn !== "function") throw new Error(`missing ${name}`);
            return Reflect.apply(fn, receiver, args);
          });
        }
      }
      return {
        errors,
        href: location.href,
        realm: (globalThis as LocationGlobal).__test_realm ?? "(fresh)",
      };
    },
    { accessors: ACCESSORS, methods: METHODS, setters: SETTERS, to: TO },
  );
  expect(result).toEqual({ errors: [], href: FROM, realm: "first" });
}, 120_000);

test("location methods and href setter still navigate for location", async ({ page }) => {
  for (const call of ["assign", "replace", "href"] as const) {
    await page.goto(FROM, { waitUntil: "domcontentloaded" });
    await page
      .evaluate(
        (input: { call: "assign" | "replace" | "href"; to: string }) => {
          if (input.call === "href") location.href = input.to;
          else {
            const fn = Reflect.get(location, input.call);
            if (typeof fn !== "function") throw new Error(`missing ${input.call}`);
            Reflect.apply(fn, location, [input.to]);
          }
        },
        { call, to: TO },
      )
      .catch(() => {});
    await page
      .waitForFunction((url: string) => location.href === url, { timeout: 15_000 }, TO)
      .catch(() => {});
    expect(await page.evaluate(() => location.href)).toBe(TO);
  }
  await page.goto(TO, { waitUntil: "domcontentloaded" });
  await page.evaluate(() => {
    (globalThis as LocationGlobal).__test_realm = "first";
  });
  await page.evaluate(() => location.reload()).catch(() => {});
  await page
    .waitForFunction(
      () => (globalThis as LocationGlobal).__test_realm === undefined,
      { timeout: 15_000 },
    )
    .catch(() => {});
  expect(await page.evaluate(() => location.href)).toBe(TO);
}, 120_000);

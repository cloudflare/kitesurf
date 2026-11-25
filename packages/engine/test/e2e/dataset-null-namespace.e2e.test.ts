// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `dataset` addresses the null-namespace attribute, so a namespaced attribute with the
// same local name is neither read, overwritten, nor removed.
// https://dom.spec.whatwg.org/#concept-element-attributes-set-value
// https://html.spec.whatwg.org/#concept-domstringmap-pairs
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("dataset writes the null-namespace attribute beside same-named namespaced ones", async ({
  page,
}) => {
  await setContent(page, "<div></div>");

  const seen = await page.evaluate(() => {
    const el = document.querySelector("div") as HTMLElement;
    el.setAttributeNS("foo", "data-my-custom-attr", "first");
    el.setAttributeNS("bar", "data-my-custom-attr", "second");
    el.dataset.myCustomAttr = "third";

    const before = {
      length: el.attributes.length,
      foo: el.getAttributeNS("foo", "data-my-custom-attr"),
      bar: el.getAttributeNS("bar", "data-my-custom-attr"),
      none: el.getAttributeNS(null, "data-my-custom-attr"),
      read: el.dataset.myCustomAttr,
      has: "myCustomAttr" in el.dataset,
    };

    delete el.dataset.myCustomAttr;

    return {
      before,
      after: {
        length: el.attributes.length,
        foo: el.getAttributeNS("foo", "data-my-custom-attr"),
        bar: el.getAttributeNS("bar", "data-my-custom-attr"),
        none: el.getAttributeNS(null, "data-my-custom-attr"),
        read: el.dataset.myCustomAttr,
      },
    };
  });

  expect(seen).toEqual({
    before: {
      length: 3,
      foo: "first",
      bar: "second",
      none: "third",
      read: "third",
      has: true,
    },
    after: {
      length: 2,
      foo: "first",
      bar: "second",
      none: null,
      read: undefined,
    },
  });
});

test("dataset keeps updating plain data-* attributes in place", async ({ page }) => {
  await setContent(page, "<div></div>");

  const seen = await page.evaluate(() => {
    const el = document.querySelector("div") as HTMLElement;
    el.dataset.foo = "1";
    el.dataset.foo = "2";
    const repeated = {
      length: el.attributes.length,
      attr: el.getAttribute("data-foo"),
      read: el.dataset.foo,
    };

    el.setAttribute("data-bar", "x");
    el.dataset.bar = "y";
    const existing = {
      length: el.attributes.length,
      attr: el.getAttribute("data-bar"),
      read: el.dataset.bar,
    };

    delete el.dataset.foo;
    const removed = {
      length: el.attributes.length,
      has: "foo" in el.dataset,
      attr: el.getAttribute("data-foo"),
    };

    return { repeated, existing, removed };
  });

  expect(seen).toEqual({
    repeated: { length: 1, attr: "2", read: "2" },
    existing: { length: 2, attr: "y", read: "y" },
    removed: { length: 1, has: false, attr: null },
  });
});

test("dataset reads markup and ignores namespaced-only attributes", async ({ page }) => {
  await setContent(page, '<div data-marked="m"></div>');

  const seen = await page.evaluate(() => {
    const el = document.querySelector("div") as HTMLElement;
    const marked = el.dataset.marked;
    const markedDescriptor = Object.getOwnPropertyDescriptor(el.dataset, "marked")?.value;
    const missing = el.dataset.missing;

    el.setAttributeNS("foo", "data-only", "v");
    const namespacedOnly = {
      read: el.dataset.only,
      attr: el.getAttributeNS("foo", "data-only"),
      has: "only" in el.dataset,
      descriptor: Object.getOwnPropertyDescriptor(el.dataset, "only")?.value,
    };

    return { marked, markedDescriptor, missing, namespacedOnly };
  });

  expect(seen.marked).toBe("m");
  expect(seen.markedDescriptor).toBe("m");
  expect(seen.missing).toBeUndefined();
  expect(seen.namespacedOnly.read).toBeUndefined();
  expect(seen.namespacedOnly.attr).toBe("v");
  expect(seen.namespacedOnly.has).toBe(false);
  expect(seen.namespacedOnly.descriptor).not.toBe("v");
});

test("dataset still rejects names that cannot be converted back", async ({ page }) => {
  await setContent(page, "<div></div>");

  const name = await page.evaluate(() => {
    const el = document.querySelector("div") as HTMLElement;
    try {
      el.dataset["bad-name"] = "x";
      return "no throw";
    } catch (error) {
      return error instanceof Error ? error.name : String(error);
    }
  });

  expect(name).toBe("SyntaxError");
});

test("dataset works on SVG elements", async ({ page }) => {
  await setContent(page, "<body></body>");

  const seen = await page.evaluate(() => {
    const SVG_NS = "http://www.w3.org/2000/svg";
    const el = document.createElementNS(SVG_NS, "g");
    el.dataset.svgThing = "v";
    return [el.dataset.svgThing, el.getAttribute("data-svg-thing")];
  });

  expect(seen).toEqual(["v", "v"]);
});

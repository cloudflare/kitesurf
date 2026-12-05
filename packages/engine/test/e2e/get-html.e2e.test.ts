// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// getHTML() writes chosen shadow roots as declarative templates, and setHTMLUnsafe() parses
// them back into shadow roots, so markup with shadow DOM survives a round trip.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("getHTML serializes serializable and listed shadow roots", async ({ page }) => {
  await setContent(page, `<!doctype html><div id="wrap"></div>`, {
    waitUntil: "domcontentloaded",
  });
  const got = await page.evaluate(() => {
    const wrap = document.getElementById("wrap")!;
    const host = document.createElement("div");
    host.textContent = "light";
    wrap.appendChild(host);
    const root = host.attachShadow({ mode: "closed", serializable: true, clonable: true });
    root.innerHTML = "<p>shadow</p>";
    const nested = document.createElement("span");
    root.appendChild(nested);
    const inner = nested.attachShadow({ mode: "open", delegatesFocus: true });
    inner.innerHTML = "<b>inner</b>";
    return {
      options: [root.serializable, root.clonable, root.delegatesFocus, inner.delegatesFocus],
      plain: wrap.getHTML() === wrap.innerHTML,
      serializable: wrap.getHTML({ serializableShadowRoots: true }),
      listed: wrap.getHTML({ shadowRoots: [inner] }),
      both: host.getHTML({ serializableShadowRoots: true, shadowRoots: [inner] }),
      fromRoot: root.getHTML({ shadowRoots: [inner] }),
      forged: (() => {
        try {
          Reflect.apply(wrap.getHTML, wrap, [{ shadowRoots: [{ _id: 1 }] }]);
          return "no error";
        } catch (e) {
          return (e as Error).name;
        }
      })(),
    };
  });
  expect(got).toEqual({
    options: [true, true, false, true],
    plain: true,
    serializable:
      '<div><template shadowrootmode="closed" shadowrootserializable="" shadowrootclonable="">' +
      "<p>shadow</p><span></span></template>light</div>",
    // inner's host sits in a shadow tree that is not serialized, so inner is never reached.
    listed: "<div>light</div>",
    both:
      '<template shadowrootmode="closed" shadowrootserializable="" shadowrootclonable="">' +
      '<p>shadow</p><span><template shadowrootmode="open" shadowrootdelegatesfocus="">' +
      "<b>inner</b></template></span></template>light",
    fromRoot:
      '<p>shadow</p><span><template shadowrootmode="open" shadowrootdelegatesfocus="">' +
      "<b>inner</b></template></span>",
    forged: "TypeError",
  });
});

test("setHTMLUnsafe attaches declarative shadow roots that innerHTML leaves as templates", async ({
  page,
}) => {
  await setContent(page, `<!doctype html><div id="a"></div><div id="b"></div>`, {
    waitUntil: "domcontentloaded",
  });
  const got = await page.evaluate(() => {
    const markup =
      '<div><template shadowrootmode="open" shadowrootserializable="">' +
      "<slot></slot></template>light</div>";
    const a = document.getElementById("a")!;
    const b = document.getElementById("b")!;
    a.innerHTML = markup;
    b.setHTMLUnsafe(markup);
    const host = b.firstElementChild!;
    return {
      innerHTMLKeepsTemplate: a.firstElementChild!.shadowRoot === null,
      attached: host.shadowRoot?.innerHTML,
      serializable: host.shadowRoot?.serializable,
      roundTrip: b.getHTML({ serializableShadowRoots: true }) === markup,
    };
  });
  expect(got).toEqual({
    innerHTMLKeepsTemplate: true,
    attached: "<slot></slot>",
    serializable: true,
    roundTrip: true,
  });
});

test("setHTMLUnsafe leaves a top-level declarative template as a child", async ({ page }) => {
  await setContent(page, `<!doctype html><div id="target"></div>`, {
    waitUntil: "domcontentloaded",
  });
  const got = await page.evaluate(() => {
    const target = document.getElementById("target")!;
    target.setHTMLUnsafe('<template shadowrootmode="open"><b>x</b></template>');
    return { shadowRoot: target.shadowRoot, child: target.firstElementChild?.localName };
  });
  expect(got).toEqual({ shadowRoot: null, child: "template" });
});

test("getHTML finds serializable roots inside read template content", async ({ page }) => {
  await setContent(page, `<!doctype html><div id="wrap"><template><div></div></template></div>`, {
    waitUntil: "domcontentloaded",
  });
  const got = await page.evaluate(() => {
    const wrap = document.getElementById("wrap")!;
    const template = wrap.firstElementChild as HTMLTemplateElement;
    const host = template.content.firstElementChild!;
    const root = host.attachShadow({ mode: "open", serializable: true });
    root.innerHTML = "<i>s</i>";
    return {
      serializable: wrap.getHTML({ serializableShadowRoots: true }),
      listed: wrap.getHTML({ shadowRoots: [root] }),
    };
  });
  const markup =
    '<template><div><template shadowrootmode="open" shadowrootserializable="">' +
    "<i>s</i></template></div></template>";
  expect(got).toEqual({ serializable: markup, listed: markup });
});

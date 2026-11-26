// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wave 7 page-script fixes: shadow-tree document.currentScript, frame Comment/Text constructors
// and blank-frame bodies, and boundary events that cross the shadow boundary
// (/uievents/mouse/mouse_boundary_events_after_removing_last_over_element.html).
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

const currentScriptHtml = `<!doctype html><html><body>
<script>
  var outer = document.currentScript;
  globalThis.__outerEl = outer;
  var host = document.createElement("div");
  document.body.appendChild(host);
  var shadow = host.attachShadow({ mode: "open" });
  var inner = document.createElement("script");
  inner.textContent = "globalThis.__innerSawNull = document.currentScript === null;";
  shadow.appendChild(inner);
  globalThis.__innerRanSync = globalThis.__innerSawNull !== undefined;
  // Negative control: an inline script inserted into the document tree still sees the outer
  // script, so only the shadow insert clears it.
  var light = document.createElement("script");
  light.textContent =
    "globalThis.__lightSawOuter = document.currentScript === globalThis.__outerEl;";
  document.body.appendChild(light);
  globalThis.__outerAfterInner = document.currentScript === outer;
  globalThis.__currentScriptReport = function () {
    return JSON.stringify({
      outerIsScript: !!outer && outer.tagName === "SCRIPT",
      innerRanSync: globalThis.__innerRanSync === true,
      innerSawNull: globalThis.__innerSawNull === true,
      lightSawOuter: globalThis.__lightSawOuter === true,
      outerRestored: globalThis.__outerAfterInner === true,
      idleNull: document.currentScript === null,
    });
  };
</script></body></html>`;

test("document.currentScript is null inside a shadow tree and restored after", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, currentScriptHtml, { waitUntil: "domcontentloaded" });

  expect(await readJsonReport(cdpSession, "globalThis.__currentScriptReport()")).toEqual({
    outerIsScript: true,
    innerRanSync: true,
    innerSawNull: true,
    lightSawOuter: true,
    outerRestored: true,
    idleNull: true,
  });
}, 60_000);

const iframeHtml = `<!doctype html><html><body>
<script>
  globalThis.__iframeReport = function () {
    var frame = document.createElement("iframe");
    document.body.appendChild(frame);
    var doc = frame.contentDocument;
    var win = frame.contentWindow;
    var comment = new win.Comment("a");
    var emptyComment = new win.Comment();
    var text = new win.Text("b");
    var report = {
      bodySynchronously: !!doc.body,
      commentOwner: comment.ownerDocument === doc,
      emptyCommentOwner: emptyComment.ownerDocument === doc,
      textOwner: text.ownerDocument === doc,
      commentData: comment.data,
      emptyCommentData: emptyComment.data,
      textData: text.data,
      commentInstance: comment instanceof win.Comment,
      hostIframe: doc.__ksHostIframe === frame,
    };
    frame.remove();
    return JSON.stringify(report);
  };
</script></body></html>`;

test("a frame window's Comment and Text constructors own their nodes", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, iframeHtml, { waitUntil: "domcontentloaded" });

  expect(await readJsonReport(cdpSession, "globalThis.__iframeReport()")).toEqual({
    bodySynchronously: true,
    commentOwner: true,
    emptyCommentOwner: true,
    textOwner: true,
    commentData: "a",
    emptyCommentData: "",
    textData: "b",
    commentInstance: true,
    hostIframe: true,
  });
}, 60_000);

const boundaryHtml = `<!doctype html><html><head><style>
  html, body { margin: 0; height: 100% }
  #container { width: 100px; height: 100px }
  #host { width: 50px; height: 50px }
  #in-shadow { width: 50px; height: 50px; background: rgb(0, 0, 255) }
</style></head><body>
<div id="container"><div id="host"></div></div>
<script>
  var host = document.getElementById("host");
  var root = host.attachShadow({ mode: "open" });
  var inner = document.createElement("div");
  inner.id = "in-shadow";
  root.appendChild(inner);
  globalThis.__events = [];
  var types = ["mouseover", "mouseout", "mouseenter", "mouseleave"];
  var nodes = [document.body, host, inner];
  for (var t = 0; t < types.length; t++) {
    for (var n = 0; n < nodes.length; n++) {
      (function (type, node) {
        node.addEventListener(type, function (event) {
          if (event.target !== node) return;
          globalThis.__events.push(type + "@" + (node.id || node.tagName));
        }, true);
      })(types[t], nodes[n]);
    }
  }
  globalThis.__removeInner = function () {
    globalThis.__removedAt = globalThis.__events.length;
    inner.remove();
  };
  globalThis.__boundaryReport = function () {
    return JSON.stringify({
      before: globalThis.__events.slice(0, globalThis.__removedAt),
      after: globalThis.__events.slice(globalThis.__removedAt),
    });
  };
</script></body></html>`;

test("removing the shadow-tree over element keeps boundary events out of the shadow", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, boundaryHtml, { waitUntil: "domcontentloaded" });

  // Enter the shadow tree, then remove its only element under the pointer and move onto body.
  // Input is dispatched asynchronously, so each step settles before the next one starts.
  await page.mouse.move(25, 25);
  await new Promise((resolve) => setTimeout(resolve, 100));
  await page.evaluate(() => (globalThis as any).__removeInner());
  await new Promise((resolve) => setTimeout(resolve, 100));
  await page.mouse.move(300, 300);
  await new Promise((resolve) => setTimeout(resolve, 100));

  const report = await readJsonReport(cdpSession, "globalThis.__boundaryReport()");
  const before = report.before as string[];
  const after = report.after as string[];

  // Entering the shadow tree reports the boundary events through the shadow host.
  expect(before, "entering the shadow host").toContain("mouseover@host");
  expect(before, "entering the shadow host").toContain("mouseenter@host");

  // Leaving the shadow host for body reports the host's out events and body's over event, targets
  // nothing at the removed node, and does not re-enter body, which the pointer never left.
  expect(after, "leaving the shadow host").toContain("mouseout@host");
  expect(after, "over event on body").toContain("mouseover@BODY");
  expect(
    after.filter((event) => event.endsWith("@in-shadow")),
    "events targeted at the removed node",
  ).toEqual([]);
  expect(
    after.filter((event) => event.startsWith("mouseenter@")),
    "spurious mouseenter after removal",
  ).toEqual([]);
}, 60_000);

const uncaughtErrorHtml = `<!doctype html><html><body>
<script>
  globalThis.__errors = [];
  window.addEventListener("error", function (event) {
    globalThis.__errors.push(event.message + "|" + (event.error && event.error.message));
  });
</script>
<script>
  throw new Error("boom");
</script>
<script>
  globalThis.__errorReport = function () {
    return JSON.stringify({ errors: globalThis.__errors });
  };
</script></body></html>`;

test("an uncaught script error reaches the window's error event once", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, uncaughtErrorHtml, { waitUntil: "domcontentloaded" });

  expect(await readJsonReport(cdpSession, "globalThis.__errorReport()")).toEqual({
    errors: ["Uncaught Error: boom|boom"],
  });
}, 60_000);

const layoutHoverHtml = `<!doctype html><html><head><style>
  body { margin: 0 }
  #red, #blue { position: absolute; left: 0; top: 0; width: 100px; height: 100px }
  #red { background: rgb(255, 0, 0) }
  #blue { background: rgb(0, 0, 255) }
  #blue:hover { background: rgb(255, 255, 0) }
</style></head><body>
<div id="red"></div>
<script>
  globalThis.__hoverEvents = [];
  globalThis.__addBlue = function () {
    var blue = document.createElement("div");
    blue.id = "blue";
    for (const type of ["mouseover", "mouseenter"]) {
      blue.addEventListener(type, function (event) {
        globalThis.__hoverEvents.push(event.type + (event.shiftKey ? ":shift" : ""));
      });
    }
    document.body.appendChild(blue);
  };
  globalThis.__hoverReport = function () {
    var blue = document.getElementById("blue");
    return JSON.stringify({
      events: globalThis.__hoverEvents,
      hovered: blue.matches(":hover"),
    });
  };
</script></body></html>`;

test("a layout change under a stationary pointer fires hover boundary events", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, layoutHoverHtml, { waitUntil: "domcontentloaded" });

  await page.mouse.move(50, 50);
  await new Promise((resolve) => setTimeout(resolve, 100));
  // The modifier is pressed before the layout change and the pointer never moves again, so the
  // boundary events must report the key state the pointer would.
  await page.keyboard.down("Shift");
  await page.evaluate(() => (globalThis as any).__addBlue());
  // A recorded layout re-runs the hover hit test without a mouse move.
  await page.screenshot();
  await new Promise((resolve) => setTimeout(resolve, 100));
  await page.evaluate(
    () =>
      new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
      ),
  );
  await new Promise((resolve) => setTimeout(resolve, 100));

  expect(await readJsonReport(cdpSession, "globalThis.__hoverReport()")).toEqual({
    events: ["mouseover:shift", "mouseenter:shift"],
    hovered: true,
  });
}, 60_000);

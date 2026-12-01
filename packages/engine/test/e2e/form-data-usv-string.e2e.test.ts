// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// FormData names and string values are USVStrings: unpaired surrogates become
// U+FFFD on the way in and lookups compare the converted form.
// https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#dom-formdata
// https://webidl.spec.whatwg.org/#idl-USVString
import { expect, test } from "./harness";
import { setContent } from "./set-content";
import { readJsonReport } from "./eval-report";

// Each fixture runs as a page script: Boa parses its \uXXXX escapes into lone
// surrogates, while a raw lone surrogate cannot be percent-encoded into the
// data URL, and strings passed through page.evaluate arrive escaped.
const EMOJI = "\u{1F600}";

const appendHtml = `<script>
  (function () {
    var replacement = "\\uFFFD";
    var loneLow = "\\uDC01";
    var loneHigh = "\\uD800";
    var loneLowLast = "\\uDFFF";

    var appended = new FormData();
    appended.append("a" + loneLow, "b" + loneLow);

    var setFd = new FormData();
    setFd.set("x" + loneHigh, "y" + loneLowLast);

    var keys = Array.from(appended.keys());
    var values = Array.from(appended.values());
    var setKeys = Array.from(setFd.keys());
    var setValues = Array.from(setFd.values());
    globalThis.__fdReport = JSON.stringify({
      get: appended.get("a" + replacement) === "b" + replacement,
      has: appended.has("a" + replacement),
      keys: keys.length === 1 && keys[0] === "a" + replacement,
      values: values.length === 1 && values[0] === "b" + replacement,
      setGet: setFd.get("x" + replacement) === "y" + replacement,
      setKeys: setKeys.length === 1 && setKeys[0] === "x" + replacement,
      setValues: setValues.length === 1 && setValues[0] === "y" + replacement,
    });
  })();
</script>`;

const constructorHtml = `<script>
  (function () {
    var replacement = "\\uFFFD";
    var loneLow = "\\uDC01";

    var form = document.createElement("form");
    var input = document.createElement("input");
    input.setAttribute("name", "n" + loneLow);
    input.value = "v" + loneLow;
    form.appendChild(input);
    document.body.appendChild(form);

    var entries = Array.from(new FormData(form).entries());
    globalThis.__fdReport = JSON.stringify({
      converted:
        entries.length === 1 &&
        entries[0][0] === "n" + replacement &&
        entries[0][1] === "v" + replacement,
    });
  })();
</script>`;

const deleteHtml = `<script>
  (function () {
    var replacement = "\\uFFFD";
    var loneHigh = "\\uD800";

    var fd = new FormData();
    fd.set("x" + loneHigh, "y");
    fd.delete("x" + replacement);
    globalThis.__fdReport = JSON.stringify({
      size: Array.from(fd.keys()).length,
      hasRaw: fd.has("x" + loneHigh),
    });
  })();
</script>`;

const surrogatePairHtml = `<script>
  (function () {
    var emoji = "\\uD83D\\uDE00";
    var fd = new FormData();
    fd.append("emoji" + emoji, "ok" + emoji);
    globalThis.__fdReport = JSON.stringify({
      value: fd.get("emoji" + emoji),
      keys: Array.from(fd.keys()),
    });
  })();
</script>`;

const asciiOrderHtml = `<script>
  (function () {
    var fd = new FormData();
    fd.append("b", "1");
    fd.append("a", "2");
    fd.append("b", "3");
    globalThis.__fdReport = JSON.stringify({
      getAll: fd.getAll("b"),
      keys: Array.from(fd.keys()),
      values: Array.from(fd.values()),
      hasA: fd.has("a"),
      hasMissing: fd.has("missing"),
    });
  })();
</script>`;

const fileBlobHtml = `<script>
  (function () {
    var fd = new FormData();
    var file = new File(["x"], "n.txt", { type: "text/plain" });
    fd.append("f", file);
    fd.append("blob", new Blob(["abcd"], { type: "text/x" }), "b.txt");

    var storedFile = fd.get("f");
    var storedBlob = fd.get("blob");
    globalThis.__fdReport = JSON.stringify({
      sameFile: storedFile === file,
      isFile: storedFile instanceof File,
      fileName: storedFile instanceof File ? storedFile.name : null,
      blobIsFile: storedBlob instanceof File,
      blobName: storedBlob instanceof File ? storedBlob.name : null,
      blobSize: storedBlob instanceof Blob ? storedBlob.size : null,
      blobType: storedBlob instanceof Blob ? storedBlob.type : null,
    });
  })();
</script>`;

const controlsHtml = `<!doctype html><form id="f">
  <textarea name="bio">hello</textarea>
  <select name="size"><option value="s">S</option><option value="m" selected>M</option></select>
  <input type="checkbox" name="agree" value="yes" checked>
  <input type="checkbox" name="decline" value="no">
</form>
<script>
  (function () {
    var form = document.getElementById("f");
    globalThis.__fdReport = JSON.stringify({
      entries: Array.from(new FormData(form).entries()),
    });
  })();
</script>`;

test("FormData.append and set convert names and values to USVString", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, appendHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__fdReport")).toEqual({
    get: true,
    has: true,
    keys: true,
    values: true,
    setGet: true,
    setKeys: true,
    setValues: true,
  });
}, 60_000);

test("FormData constructor converts form control names and values to USVString", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, constructorHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__fdReport")).toEqual({ converted: true });
}, 60_000);

test("FormData.delete matches the USVString form of a stored name", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, deleteHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__fdReport")).toEqual({
    size: 0,
    hasRaw: false,
  });
}, 60_000);

test("FormData keeps valid surrogate pairs unchanged", async ({ page, cdpSession }) => {
  await setContent(page, surrogatePairHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__fdReport")).toEqual({
    value: "ok" + EMOJI,
    keys: ["emoji" + EMOJI],
  });
}, 60_000);

test("FormData keeps ASCII entries and iteration order unchanged", async ({ page, cdpSession }) => {
  await setContent(page, asciiOrderHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__fdReport")).toEqual({
    getAll: ["1", "3"],
    keys: ["b", "a", "b"],
    values: ["1", "2", "3"],
    hasA: true,
    hasMissing: false,
  });
}, 60_000);

test("FormData keeps File and Blob entries unchanged", async ({ page, cdpSession }) => {
  await setContent(page, fileBlobHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__fdReport")).toEqual({
    sameFile: true,
    isFile: true,
    fileName: "n.txt",
    blobIsFile: true,
    blobName: "b.txt",
    blobSize: 4,
    blobType: "text/x",
  });
}, 60_000);

test("FormData collects textarea, select, and checkbox entries unchanged", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, controlsHtml, { waitUntil: "domcontentloaded" });
  expect(await readJsonReport(cdpSession, "globalThis.__fdReport")).toEqual({
    entries: [
      ["bio", "hello"],
      ["size", "m"],
      ["agree", "yes"],
    ],
  });
}, 60_000);

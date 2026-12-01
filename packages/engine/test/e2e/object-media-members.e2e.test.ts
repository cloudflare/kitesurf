// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLObjectElement exposes the constraint-validation API and its own form getter; media
// elements expose preservesPitch and srcObject. Validation libraries feature-detect
// checkValidity() on every element they scan.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface Window {
    __ksObjectMedia?: {
      object: {
        willValidate: boolean;
        valid: boolean;
        message: string;
        check: boolean;
        report: boolean;
        validityIsValidityState: boolean;
        customError: boolean;
        formMatches: boolean;
        nestedFormMatches: boolean;
        missingFormIsNull: boolean;
      };
      media: {
        videoDefault: boolean;
        videoAfterSet: boolean;
        audioDefault: boolean;
        srcObjectDefault: unknown;
        srcObjectMatches: boolean;
      };
      prototypeMembers: string[];
    };
  }
}

test("HTMLObjectElement has the validation API and a form getter", async ({ page }) => {
  await setContent(
    page,
    "<form id=owner><object id=explicit form=owner></object><object id=missing form=missing></object><div><object id=nested></object></div></form>",
  );
  const result = await page.evaluate(() => {
    const explicit = document.getElementById("explicit") as HTMLObjectElement;
    const missing = document.getElementById("missing") as HTMLObjectElement;
    const nested = document.getElementById("nested") as HTMLObjectElement;
    const owner = document.getElementById("owner") as HTMLFormElement;
    const before = {
      valid: explicit.validity.valid,
      message: explicit.validationMessage,
      check: explicit.checkValidity(),
      report: explicit.reportValidity(),
    };
    explicit.setCustomValidity("nope");
    return {
      willValidate: explicit.willValidate,
      valid: before.valid,
      message: before.message,
      check: before.check,
      report: before.report,
      validityIsValidityState: explicit.validity instanceof ValidityState,
      customError: explicit.validity.customError,
      formMatches: explicit.form === owner,
      nestedFormMatches: nested.form === owner,
      missingFormIsNull: missing.form === null,
    };
  });
  expect(result).toEqual({
    willValidate: false,
    valid: true,
    message: "",
    check: true,
    report: true,
    validityIsValidityState: true,
    customError: true,
    formMatches: true,
    nestedFormMatches: true,
    missingFormIsNull: true,
  });
});

test("media elements store preservesPitch and srcObject", async ({ page }) => {
  await setContent(page, "<p>media</p>");
  const result = await page.evaluate(() => {
    const video = document.createElement("video");
    const audio = document.createElement("audio");
    const blob = new Blob(["x"], { type: "video/mp4" });
    const defaultPitch = video.preservesPitch;
    video.preservesPitch = false;
    video.srcObject = blob;
    return {
      videoDefault: defaultPitch,
      videoAfterSet: video.preservesPitch,
      audioDefault: audio.preservesPitch,
      srcObjectDefault: document.createElement("video").srcObject,
      srcObjectMatches: video.srcObject === blob,
    };
  });
  expect(result).toEqual({
    videoDefault: true,
    videoAfterSet: false,
    audioDefault: true,
    srcObjectDefault: null,
    srcObjectMatches: true,
  });
});

// Negative control: a page <script> (V8) sees the same members on the prototypes.
test("a page script sees the same object and media members", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const form = document.createElement("form");
      form.id = "owner";
      const explicit = document.createElement("object");
      explicit.setAttribute("form", "owner");
      const missing = document.createElement("object");
      missing.setAttribute("form", "missing");
      const nested = document.createElement("object");
      const wrapper = document.createElement("div");
      wrapper.append(nested);
      form.append(explicit, missing, wrapper);
      document.body.append(form);
      const before = {
        valid: explicit.validity.valid,
        message: explicit.validationMessage,
        check: explicit.checkValidity(),
        report: explicit.reportValidity(),
      };
      explicit.setCustomValidity("nope");

      const video = document.createElement("video");
      const audio = document.createElement("audio");
      const blob = new Blob(["x"], { type: "video/mp4" });
      const defaultPitch = video.preservesPitch;
      video.preservesPitch = false;
      video.srcObject = blob;

      const objectMembers = ["willValidate", "validity", "validationMessage", "checkValidity", "reportValidity", "setCustomValidity", "form"];
      const mediaMembers = ["preservesPitch", "srcObject"];
      window.__ksObjectMedia = {
        object: {
          willValidate: explicit.willValidate,
          valid: before.valid,
          message: before.message,
          check: before.check,
          report: before.report,
          validityIsValidityState: explicit.validity instanceof ValidityState,
          customError: explicit.validity.customError,
          formMatches: explicit.form === form,
          nestedFormMatches: nested.form === form,
          missingFormIsNull: missing.form === null,
        },
        media: {
          videoDefault: defaultPitch,
          videoAfterSet: video.preservesPitch,
          audioDefault: audio.preservesPitch,
          srcObjectDefault: document.createElement("video").srcObject,
          srcObjectMatches: video.srcObject === blob,
        },
        prototypeMembers: objectMembers
          .filter((name) => Object.getOwnPropertyDescriptor(HTMLObjectElement.prototype, name) !== undefined)
          .concat(
            mediaMembers.filter(
              (name) => Object.getOwnPropertyDescriptor(HTMLVideoElement.prototype, name) !== undefined,
            ),
          ),
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksObjectMedia);
  expect(result).toEqual({
    object: {
      willValidate: false,
      valid: true,
      message: "",
      check: true,
      report: true,
      validityIsValidityState: true,
      customError: true,
      formMatches: true,
      nestedFormMatches: true,
      missingFormIsNull: true,
    },
    media: {
      videoDefault: true,
      videoAfterSet: false,
      audioDefault: true,
      srcObjectDefault: null,
      srcObjectMatches: true,
    },
    prototypeMembers: [
      "willValidate",
      "validity",
      "validationMessage",
      "checkValidity",
      "reportValidity",
      "setCustomValidity",
      "form",
      "preservesPitch",
      "srcObject",
    ],
  });
});

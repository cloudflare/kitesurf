// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ToggleEvent, CommandEvent, and FormDataEvent are real Event subclasses, and the
// dispatchers construct them.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("ToggleEvent, CommandEvent, and FormDataEvent constructors", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const source = document.createElement("div");
    const toggleInit: ToggleEventInit & { source: Element } = {
      oldState: "closed",
      newState: "open",
      source,
    };
    const toggle = new ToggleEvent("toggle", toggleInit);
    const CommandEventCtor = Reflect.get(globalThis, "CommandEvent") as new (
      type: string,
      init?: Record<string, unknown>,
    ) => Event;
    const command = new CommandEventCtor("command", { source, command: "show-modal" });
    const data = new FormData();
    const formData = new FormDataEvent("formdata", { formData: data });
    let missingFormData = "";
    try {
      new FormDataEvent("formdata", {} as FormDataEventInit);
    } catch (error) {
      missingFormData = (error as { name?: string }).name || "";
    }
    return {
      toggle: {
        isEvent: toggle instanceof Event,
        isToggleEvent: toggle instanceof ToggleEvent,
        oldState: toggle.oldState,
        newState: toggle.newState,
        source: Reflect.get(toggle, "source") === source,
      },
      command: {
        isEvent: command instanceof Event,
        isCommandEvent: command instanceof CommandEventCtor,
        source: Reflect.get(command, "source") === source,
        command: Reflect.get(command, "command"),
      },
      formData: {
        isEvent: formData instanceof Event,
        isFormDataEvent: formData instanceof FormDataEvent,
        formData: formData.formData === data,
      },
      missingFormData,
    };
  });
  expect(result).toEqual({
    toggle: {
      isEvent: true,
      isToggleEvent: true,
      oldState: "closed",
      newState: "open",
      source: true,
    },
    command: {
      isEvent: true,
      isCommandEvent: true,
      source: true,
      command: "show-modal",
    },
    formData: { isEvent: true, isFormDataEvent: true, formData: true },
    missingFormData: "TypeError",
  });
}, 60_000);

test("summary clicks and FormData construction dispatch the real events", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    document.body.innerHTML =
      '<details id="d"><summary id="s">summary</summary><p>body</p></details>' +
      '<form id="f"><input name="a" value="1"></form>';
    const details = document.getElementById("d") as HTMLDetailsElement;
    const summary = document.getElementById("s") as HTMLElement;
    const form = document.getElementById("f") as HTMLFormElement;
    const toggles: Array<Record<string, unknown>> = [];
    details.addEventListener("toggle", (event) => {
      const toggle = event as ToggleEvent;
      toggles.push({
        isToggleEvent: event instanceof ToggleEvent,
        oldState: toggle.oldState,
        newState: toggle.newState,
      });
    });
    summary.click();
    summary.click();
    let formDataEvent: Record<string, unknown> | null = null;
    form.addEventListener("formdata", (event) => {
      const formData = event as FormDataEvent;
      formDataEvent = {
        isFormDataEvent: event instanceof FormDataEvent,
        formData: formData.formData instanceof FormData,
      };
    });
    const built = new FormData(form);
    return { toggles, formDataEvent, formValue: built.get("a") };
  });
  expect(result.toggles).toEqual([
    { isToggleEvent: true, oldState: "closed", newState: "open" },
    { isToggleEvent: true, oldState: "open", newState: "closed" },
  ]);
  expect(result.formDataEvent).toEqual({
    isFormDataEvent: true,
    formData: true,
  });
  expect(result.formValue).toBe("1");
}, 60_000);

test("CommandEvent rejects a source that is not an Element", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const CommandEventCtor = Reflect.get(globalThis, "CommandEvent") as new (
      type: string,
      init?: Record<string, unknown>,
    ) => Event;
    const outcome = (source: unknown): string => {
      try {
        new CommandEventCtor("test", { source });
        return "did-not-throw";
      } catch (error) {
        return (error as { name?: string }).name || "";
      }
    };
    return {
      boolean: outcome(false),
      object: outcome({}),
      request: outcome(new XMLHttpRequest()),
    };
  });
  expect(result).toEqual({
    boolean: "TypeError",
    object: "TypeError",
    request: "TypeError",
  });
}, 60_000);

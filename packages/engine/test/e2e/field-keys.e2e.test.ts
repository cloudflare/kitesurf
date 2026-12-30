// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { KeyInput, Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// "Will iii mmm" wraps before "mmm", so its first line ends at offset 9.
// That is also where the second line starts.
const PAGE = `<!doctype html><style>
  body { margin: 0 }
  input, textarea { position: absolute; left: 20px; margin: 0; padding: 0; border: 0;
    font: 20px/30px Arial }
  textarea { top: 10px; width: 100px; height: 90px }
  input { top: 120px; width: 160px; height: 30px }
  #email { top: 160px }
</style><textarea id="area">Will iii mmm</textarea><input id="text"><input id="email" type="email">
<script>
  globalThis.__log = [];
  const record = (event) => {
    const { id } = event.target;
    const type = event.inputType ? event.type + " " + event.inputType : event.type;
    __log.push(id + ":" + type);
  };
  for (const type of ["keydown", "beforeinput", "input", "select", "selectionchange", "keyup"]) {
    for (const field of document.querySelectorAll("input, textarea")) {
      field.addEventListener(type, record);
    }
  }
</script>`;

type FieldId = "area" | "text" | "email";

async function start(page: Page, id: FieldId, value: string, caret: number): Promise<void> {
  await page.evaluate(
    (fieldId, text, offset) => {
      const field = document.getElementById(fieldId) as HTMLInputElement;
      field.value = text;
      field.focus();
      if (fieldId !== "email") field.setSelectionRange(offset, offset);
    },
    id,
    value,
    caret,
  );
}

const read = (page: Page, id: FieldId) =>
  page.$eval(`#${id}`, (element) => {
    const field = element as HTMLInputElement;
    return [field.value, field.selectionStart, field.selectionEnd, field.selectionDirection];
  });

async function selected(page: Page, id: FieldId): Promise<[number, number]> {
  const [, from, to] = await read(page, id);
  return [from as number, to as number];
}

async function chord(page: Page, modifiers: KeyInput[], key: KeyInput): Promise<void> {
  for (const modifier of modifiers) await page.keyboard.down(modifier);
  await page.keyboard.press(key);
  for (const modifier of modifiers) await page.keyboard.up(modifier);
}

async function clicks(page: Page, x: number, y: number, count: number): Promise<void> {
  await page.mouse.move(x, y);
  for (let clickCount = 1; clickCount <= count; clickCount++) {
    await page.mouse.down({ clickCount });
    await page.mouse.up({ clickCount });
  }
}

test("the arrow keys, Home and End follow the lines of a textarea", async ({ page }) => {
  await setContent(page, PAGE);
  await start(page, "area", "Will iii mmm", 2);
  const offsets: number[] = [];
  for (const key of ["ArrowDown", "End", "Home", "ArrowUp", "ArrowRight"] as const) {
    await page.keyboard.press(key);
    offsets.push((await selected(page, "area"))[0]);
  }
  expect(offsets).toEqual([10, 12, 9, 0, 1]);

  await page.keyboard.press("End");
  await page.keyboard.press("Home");
  expect(await selected(page, "area"), "Home on the line that End went to").toEqual([0, 0]);
  await page.keyboard.press("PageDown");
  expect(await selected(page, "area")).toEqual([12, 12]);
}, 120_000);

test("Shift extends a selection from its caret and typing replaces it", async ({ page }) => {
  await setContent(page, PAGE);
  await start(page, "text", "Will iii mmm", 5);
  await chord(page, ["Shift"], "ArrowLeft");
  await chord(page, ["Shift", "Control"], "ArrowLeft");
  expect(await read(page, "text")).toEqual(["Will iii mmm", 0, 5, "backward"]);
  await chord(page, ["Shift"], "End");
  expect(await read(page, "text")).toEqual(["Will iii mmm", 5, 12, "forward"]);
  await page.keyboard.type("X");
  expect(await read(page, "text")).toEqual(["Will X", 6, 6, "forward"]);
  await chord(page, ["Shift"], "Home");
  await page.keyboard.press("ArrowRight");
  expect(await selected(page, "text"), "an arrow key leaves the selection").toEqual([6, 6]);
}, 120_000);

test("Control goes by words and to the ends, and deletes words", async ({ page }) => {
  await setContent(page, PAGE);
  await start(page, "area", "Will iii mmm", 6);
  const presses: Array<[KeyInput, number]> = [
    ["ArrowRight", 8],
    ["ArrowLeft", 5],
    ["End", 12],
    ["Home", 0],
  ];
  for (const [key, offset] of presses) {
    await chord(page, ["Control"], key);
    expect(await selected(page, "area"), key).toEqual([offset, offset]);
  }
  await chord(page, ["Control"], "Delete");
  expect(await read(page, "area")).toEqual([" iii mmm", 0, 0, "forward"]);
  await chord(page, ["Control"], "End");
  await chord(page, ["Control"], "Backspace");
  expect(await read(page, "area")).toEqual([" iii ", 5, 5, "forward"]);
}, 120_000);

test("a field without a selection API is edited at its caret too", async ({ page }) => {
  await setContent(page, PAGE);
  await start(page, "email", "ann@example.com", 0);
  await page.keyboard.press("Home");
  await page.keyboard.type("jo");
  expect((await read(page, "email"))[0]).toBe("joann@example.com");
  await chord(page, ["Control"], "a");
  await page.keyboard.type("me@example.com");
  expect((await read(page, "email"))[0]).toBe("me@example.com");
  await clicks(page, 100, 175, 3);
  await page.keyboard.press("Delete");
  expect((await read(page, "email"))[0]).toBe("");
}, 120_000);

test("a key fires its events in order, and a page can cancel it", async ({ page }) => {
  await setContent(page, PAGE);
  // Selection events come in tasks after the key.
  // Another timer that starts later runs behind them.
  const taken = () =>
    page.evaluate(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
      const log: string[] = Reflect.get(globalThis, "__log");
      return log.splice(0);
    });
  await start(page, "text", "Will iii", 8);
  await taken();
  await page.keyboard.press("ArrowLeft");
  expect((await taken()).sort()).toEqual(["text:keydown", "text:keyup", "text:selectionchange"]);

  await page.keyboard.down("Shift");
  await taken();
  await page.keyboard.press("ArrowLeft");
  const extended = await taken();
  expect(extended[0]).toBe("text:keydown");
  expect(extended.filter((entry) => /select/.test(entry))).toEqual([
    "text:select",
    "text:selectionchange",
  ]);
  await page.keyboard.up("Shift");
  await page.keyboard.press("End");
  await taken();

  await chord(page, ["Control"], "Backspace");
  const deleted = async () => (await taken()).filter((entry) => /input|selection/.test(entry));
  expect(await deleted()).toEqual([
    "text:beforeinput deleteWordBackward",
    "text:input deleteWordBackward",
    "text:selectionchange",
  ]);

  await start(page, "text", "Will iii mmm", 2);
  await chord(page, ["Shift"], "ArrowRight");
  await taken();
  await chord(page, ["Control"], "Backspace");
  expect(await deleted(), "only the selection goes").toEqual([
    "text:beforeinput deleteContentBackward",
    "text:input deleteContentBackward",
    "text:selectionchange",
  ]);
  expect((await read(page, "text"))[0]).toBe("Wil iii mmm");

  await start(page, "text", "Will iii", 8);
  await page.evaluate(() =>
    document.getElementById("text")!.addEventListener("keydown", (e) => e.preventDefault()),
  );
  await page.keyboard.press("Home");
  await chord(page, ["Control"], "a");
  await chord(page, ["Control"], "Backspace");
  expect(await read(page, "text")).toEqual(["Will iii", 8, 8, "none"]);
}, 120_000);

test("the caret moves in a read-only field but nothing is edited", async ({ page }) => {
  await setContent(page, PAGE);
  await start(page, "text", "Will iii", 8);
  await page.evaluate(() => document.getElementById("text")!.setAttribute("readonly", ""));
  await chord(page, ["Shift", "Control"], "ArrowLeft");
  expect(await selected(page, "text")).toEqual([5, 8]);
  await page.keyboard.press("Delete");
  await chord(page, ["Control"], "Backspace");
  await page.keyboard.type("X");
  expect((await read(page, "text"))[0]).toBe("Will iii");
}, 120_000);

test("a Backspace that moves the focus deletes in the new field", async ({ page }) => {
  await setContent(page, PAGE);
  await start(page, "text", "12", 2);
  await start(page, "area", "", 0);
  await page.evaluate(() =>
    document.getElementById("area")!.addEventListener("keydown", () => {
      document.getElementById("text")!.focus();
    }),
  );
  await page.keyboard.press("Backspace");
  expect((await read(page, "text"))[0]).toBe("1");
}, 120_000);

test("two clicks select a word and three a paragraph, and a drag goes on", async ({ page }) => {
  await setContent(page, PAGE);
  await start(page, "area", "Will iii mmm", 0);
  await clicks(page, 35, 25, 2);
  expect(await selected(page, "area")).toEqual([0, 4]);
  await clicks(page, 35, 25, 3);
  expect(await selected(page, "area")).toEqual([0, 12]);

  await clicks(page, 63, 25, 1);
  await page.mouse.down({ clickCount: 2 });
  expect(await selected(page, "area"), "the second word").toEqual([5, 8]);
  await page.mouse.move(25, 25);
  expect(await read(page, "area")).toEqual(["Will iii mmm", 0, 8, "backward"]);
  await page.mouse.move(40, 55);
  expect(await read(page, "area")).toEqual(["Will iii mmm", 5, 12, "forward"]);
  await page.mouse.up({ clickCount: 2 });
}, 120_000);

test("a drag that leaves the field still selects", async ({ page }) => {
  await setContent(page, PAGE);
  const value = "Will the milliner limit immense illumination";
  await start(page, "text", value, 0);
  await page.mouse.move(21, 135);
  await page.mouse.down();
  await page.mouse.move(100, 300);
  const [from, inside] = await selected(page, "text");
  expect(from).toBe(0);
  expect(inside).toBeGreaterThan(4);
  await page.mouse.move(400, 300);
  expect((await selected(page, "text"))[1]).toBeGreaterThan(inside);
  expect(await page.$eval("#text", (field) => field.scrollLeft)).toBeGreaterThan(0);
  await page.mouse.up();
  await page.mouse.move(30, 300);
  expect((await selected(page, "text"))[1], "after the release").toBeGreaterThan(inside);
}, 120_000);

test("a field comes back to its caret with the focus, but not under a click", async ({ page }) => {
  await setContent(page, PAGE);
  const value = "Will the milliner limit immense illumination";
  await start(page, "text", "", 0);
  await page.keyboard.type(value);
  const scrollLeft = () => page.$eval("#text", (field) => field.scrollLeft);
  const end = await scrollLeft();
  expect(end).toBeGreaterThan(0);
  await page.evaluate(() => document.getElementById("area")!.focus());
  expect(await scrollLeft()).toBe(0);
  await page.evaluate(() => document.getElementById("text")!.focus());
  expect(await scrollLeft()).toBe(end);

  await page.evaluate(() => document.getElementById("area")!.focus());
  await page.mouse.click(21, 135);
  expect(await selected(page, "text")).toEqual([0, 0]);
  expect(await scrollLeft()).toBe(0);
}, 120_000);

test("editing commands take the place of what their key does", async ({ page, cdpSession }) => {
  await setContent(page, PAGE);
  const press = async (key: string, commands?: string[]) => {
    const event = { key, code: key, modifiers: commands ? 0 : 4 };
    await cdpSession.send("Input.dispatchKeyEvent", { type: "rawKeyDown", ...event, commands });
    await cdpSession.send("Input.dispatchKeyEvent", { type: "keyUp", ...event });
  };
  await start(page, "area", "Will iii mmm", 7);
  await press("ArrowLeft");
  expect(await selected(page, "area"), "Command alone is no key of ours").toEqual([7, 7]);
  const moves: Array<[string, number, number]> = [
    ["moveWordLeft", 5, 5],
    ["moveToRightEndOfLine", 9, 9],
    ["moveToBeginningOfLine", 0, 0],
    ["moveDown", 9, 9],
    ["moveToEndOfDocumentAndModifySelection", 9, 12],
    ["selectAll", 0, 12],
  ];
  for (const [command, from, to] of moves) {
    await press("ArrowLeft", [command]);
    expect(await selected(page, "area"), command).toEqual([from, to]);
  }
  await start(page, "area", "Will iii mmm", 2);
  await press("End", ["scrollToEndOfDocument"]);
  expect(await selected(page, "area"), "a command that only scrolls").toEqual([9, 9]);
  await start(page, "area", "Will iii mmm", 6);
  await press("Backspace", ["deleteToBeginningOfLine"]);
  expect((await read(page, "area"))[0]).toBe("ii mmm");
}, 120_000);

test("a framework that mirrors the value keeps the text and the caret", async ({ page }) => {
  await setContent(page, PAGE);
  await page.evaluate(() => {
    for (const field of document.querySelectorAll<HTMLInputElement>("#area, #text")) {
      field.addEventListener("input", () => {
        field.defaultValue = field.value;
      });
    }
  });
  for (const id of ["area", "text"] as const) {
    await start(page, id, "Will iii", 4);
    await page.keyboard.type("XY");
    await page.keyboard.press("ArrowLeft");
    expect(await read(page, id), id).toEqual(["WillXY iii", 5, 5, "forward"]);
  }
}, 120_000);

test("a password shows its letters once a page makes it plain text", async ({ browserFactory }) => {
  // The offsets are those of Arial, which only this font profile has.
  const browser = await browserFactory({ query: "?ks_font_profile=macos" });
  const page = (await browser.pages())[0] ?? (await browser.newPage());
  await setContent(page, PAGE);
  await page.evaluate(() => document.getElementById("text")!.setAttribute("type", "password"));
  await start(page, "text", "", 0);
  await page.keyboard.type("Will iii mmm");
  // The marks are all as wide as each other, and the letters are not.
  // So a click at one place is behind another offset.
  await page.mouse.click(76, 135);
  const [behindMarks] = await selected(page, "text");
  await page.evaluate(() => document.getElementById("text")!.setAttribute("type", "text"));
  await page.mouse.click(76, 135);
  const [behindLetters] = await selected(page, "text");
  expect([behindMarks, behindLetters]).toEqual([8, 9]);
}, 120_000);

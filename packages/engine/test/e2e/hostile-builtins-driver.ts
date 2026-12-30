// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drives the hostile page the same way for the Chrome recording and the engine test: navigate,
// wait for the page's console completion line, evaluate, click, read the DOM and take the log.

export interface HostilePage {
  goto(
    url: string,
    options?: { waitUntil?: "load" | "domcontentloaded"; timeout?: number },
  ): Promise<unknown>;
  evaluate(script: string): Promise<unknown>;
  click(selector: string): Promise<unknown>;
  createCDPSession(): Promise<HostileCdp>;
}

export interface HostileCdp {
  send(method: string, params?: unknown): Promise<unknown>;
  on(event: string, listener: (event: unknown) => void): unknown;
}

export interface HostileRecording {
  counts: Record<string, number>;
  samples: Record<string, string[]>;
}

export interface OwnProperties {
  window: string[];
  document: string[];
  navigator: string[];
}

function stringList(value: unknown, label: string): string[] {
  if (!Array.isArray(value)) throw new Error(`${label} is not an array`);
  const out: string[] = [];
  for (const item of value) {
    if (typeof item !== "string") throw new Error(`${label} contains a non-string`);
    out.push(item);
  }
  return out;
}

function stringMap(value: unknown, label: string): Record<string, string[]> {
  if (typeof value !== "object" || value === null) throw new Error(`${label} is not an object`);
  const out: Record<string, string[]> = {};
  for (const key of Object.keys(value)) {
    out[key] = stringList(Reflect.get(value, key), `${label}.${key}`);
  }
  return out;
}

function numberMap(value: unknown, label: string): Record<string, number> {
  if (typeof value !== "object" || value === null) throw new Error(`${label} is not an object`);
  const out: Record<string, number> = {};
  for (const key of Object.keys(value)) {
    const item: unknown = Reflect.get(value, key);
    if (typeof item !== "number") throw new Error(`${label}.${key} is not a number`);
    out[key] = item;
  }
  return out;
}

export function validateRecording(value: unknown): HostileRecording {
  if (typeof value !== "object" || value === null) {
    throw new Error("hostile recording is not an object");
  }
  if (!("counts" in value) || !("samples" in value)) {
    throw new Error("hostile recording lacks counts or samples");
  }
  return {
    counts: numberMap(value.counts, "counts"),
    samples: stringMap(value.samples, "samples"),
  };
}

export function parseRecording(raw: unknown): HostileRecording {
  if (typeof raw !== "string") throw new Error("hostile page did not return JSON text");
  return validateRecording(JSON.parse(raw));
}

export function validateOwnProperties(value: unknown): OwnProperties {
  if (typeof value !== "object" || value === null) {
    throw new Error("own property probe is not an object");
  }
  if (!("window" in value) || !("document" in value) || !("navigator" in value)) {
    throw new Error("own property probe lacks window, document or navigator");
  }
  return {
    window: stringList(value.window, "window"),
    document: stringList(value.document, "document"),
    navigator: stringList(value.navigator, "navigator"),
  };
}

export function parseOwnProperties(raw: unknown): OwnProperties {
  if (typeof raw !== "string") throw new Error("own property probe did not return JSON text");
  return validateOwnProperties(JSON.parse(raw));
}

function consoleSaysDone(event: unknown): boolean {
  if (typeof event !== "object" || event === null || !("args" in event)) return false;
  const args = event.args;
  if (!Array.isArray(args) || args.length === 0) return false;
  const first: unknown = args[0];
  return (
    typeof first === "object" &&
    first !== null &&
    "value" in first &&
    first.value === "HOSTILE_DONE"
  );
}

function exceptionText(event: unknown): string {
  if (typeof event !== "object" || event === null || !("exceptionDetails" in event)) return "";
  const details = event.exceptionDetails;
  if (typeof details !== "object" || details === null) return "";
  if ("exception" in details) {
    const exception = details.exception;
    if (
      typeof exception === "object" &&
      exception !== null &&
      "description" in exception &&
      typeof exception.description === "string"
    ) {
      return exception.description.split("\n")[0] ?? "";
    }
  }
  if ("text" in details && typeof details.text === "string") return details.text;
  return "";
}

function consoleErrorText(event: unknown): string {
  if (typeof event !== "object" || event === null) return "";
  if (!("type" in event) || event.type !== "error") return "";
  if (!("args" in event) || !Array.isArray(event.args)) return "";
  const parts: string[] = [];
  for (const arg of event.args) {
    if (typeof arg !== "object" || arg === null) continue;
    if ("value" in arg && typeof arg.value === "string") parts.push(arg.value);
    else if ("description" in arg && typeof arg.description === "string") {
      parts.push(arg.description.split("\n")[0] ?? "");
    }
  }
  return parts.join(" ");
}

export async function driveHostilePage(page: HostilePage, url: string): Promise<HostileRecording> {
  const cdp = await page.createCDPSession();
  await cdp.send("Runtime.enable", {});
  const errors: string[] = [];
  const note = (text: string) => {
    if (text !== "" && errors.length < 5) errors.push(text.slice(0, 300));
  };
  let doneResolve: () => void = () => {};
  const done = new Promise<void>((resolve) => {
    doneResolve = resolve;
  });
  cdp.on("Runtime.exceptionThrown", (event) => note(exceptionText(event)));
  cdp.on("Runtime.consoleAPICalled", (event) => {
    if (consoleSaysDone(event)) doneResolve();
    else note(consoleErrorText(event));
  });
  await page.goto(url, { waitUntil: "domcontentloaded", timeout: 30_000 });
  let timer: ReturnType<typeof setTimeout> | undefined;
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      const detail = errors.length === 0 ? "" : `; page errors: ${errors.join(" | ")}`;
      reject(new Error(`hostile page did not finish: ${url}${detail}`));
    }, 45_000);
  });
  try {
    await Promise.race([done, timeout]);
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
  await page.evaluate("document.getElementById('out').textContent");
  await page.evaluate("document.querySelectorAll('li').length");
  await cdp.send("DOM.getDocument", { depth: 2 });
  await page.click("#btn");
  await page.evaluate("document.getElementById('clicks').textContent");
  const raw = await page.evaluate("globalThis.__hostileTake()");
  return parseRecording(raw);
}

export async function readOwnProperties(page: HostilePage, url: string): Promise<OwnProperties> {
  await page.goto(url, { waitUntil: "load", timeout: 30_000 });
  const raw = await page.evaluate(
    "JSON.stringify({" +
      "window: Object.getOwnPropertyNames(window).sort()," +
      "document: Object.getOwnPropertyNames(document).sort()," +
      "navigator: Object.getOwnPropertyNames(navigator).sort()" +
      "})",
  );
  return parseOwnProperties(raw);
}

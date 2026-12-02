// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// navigator.clipboard: the same-document, in-memory clipboard. Writes stay in this document's
// isolate, so read()/readText() only see what this document wrote: the system clipboard, other
// pages of the origin, and permission prompts are out of scope.

// Page code reaches this module through Boa, so a page record arrives as a bridged object whose
// prototype is not this realm's Object.prototype. Reject only values that cannot be a record.
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

// WebIDL converts a Promise<Blob> value through its `then` method, so a bridged page promise is a
// thenable rather than an instance of this realm's Promise.
function isBlobOrPromise(value: unknown): value is Blob | PromiseLike<Blob> {
  if (value instanceof Blob) return true;
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    typeof (value as { then?: unknown }).then === "function"
  );
}

// WebIDL DOMString conversion throws for a Symbol; String(Symbol()) would return text.
function toDOMString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

/**
 * Install navigator.clipboard and, when the page has none, the Clipboard and ClipboardItem
 * globals.
 */
export function installClipboard(navigator: object, global: object): void {
  class ClipboardItem {
    #items: Map<string, Blob | PromiseLike<Blob>>;

    constructor(items: Record<string, Blob | PromiseLike<Blob>>) {
      if (!isRecord(items)) throw new TypeError("The items argument must be an object.");
      const entries = Object.entries(items);
      if (entries.length === 0) throw new TypeError("The items argument must not be empty.");
      this.#items = new Map();
      for (const [type, value] of entries) {
        if (!isBlobOrPromise(value)) {
          throw new TypeError(`The item for "${type}" must be a Blob or a Promise<Blob>.`);
        }
        this.#items.set(type, value);
      }
    }

    get types(): string[] {
      return [...this.#items.keys()];
    }

    async getType(type: string): Promise<Blob> {
      const key = String(type);
      const item = this.#items.get(key);
      if (item === undefined) {
        throw new DOMException(`The type "${key}" was not found.`, "NotFoundError");
      }
      return await item;
    }

    static supports(type: string): boolean {
      return type === "text/plain" || type === "text/html";
    }
  }

  // Only the installer's own construction may build the clipboard: page code that calls
  // `new Clipboard()` must throw, as Chrome's does.
  let constructible = false;
  class Clipboard {
    #text = "";
    #items: ClipboardItem[] = [];

    constructor() {
      if (!constructible) throw new TypeError("Illegal constructor");
    }

    async writeText(text: string): Promise<void> {
      const value = toDOMString(text);
      this.#text = value;
      this.#items = [
        new ClipboardItem({ "text/plain": new Blob([value], { type: "text/plain" }) }),
      ];
    }

    async readText(): Promise<string> {
      if (this.#text !== "") return this.#text;
      const item = this.#items.find((entry) => entry.types.includes("text/plain"));
      if (!item) return "";
      return await (await item.getType("text/plain")).text();
    }

    async write(items: ClipboardItem[]): Promise<void> {
      this.#items = Array.from(items);
      this.#text = "";
    }

    async read(): Promise<ClipboardItem[]> {
      return [...this.#items];
    }
  }

  constructible = true;
  const clipboard = new Clipboard();
  constructible = false;
  Object.defineProperty(navigator, "clipboard", {
    value: clipboard,
    writable: false,
    configurable: true,
    enumerable: true,
  });

  const pageGlobal = global as { Clipboard?: unknown; ClipboardItem?: unknown };
  if (typeof pageGlobal.Clipboard === "undefined") {
    Object.defineProperty(global, "Clipboard", {
      value: Clipboard,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
  if (typeof pageGlobal.ClipboardItem === "undefined") {
    Object.defineProperty(global, "ClipboardItem", {
      value: ClipboardItem,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
}

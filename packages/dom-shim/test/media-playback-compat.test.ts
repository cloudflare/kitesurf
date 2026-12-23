// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers media playback state, TimeRanges, MediaError, text tracks, image
// selection and loading, tables, and embedded elements.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ELEMENT_NODE, HTML_NS, SVG_NS } from "../src/constants.js";
import { HTML_ELEMENT_INTERFACES } from "../src/element/index.js";
import type { Element } from "../src/element/index.js";
import { HTMLElement } from "../src/element/html-element.js";
import {
  HTMLAudioElement,
  HTMLMediaElement,
  HTMLVideoElement,
  MEDIA_IDL_INTERFACES,
  MediaError,
  TimeRanges,
  VTTCue,
} from "../src/element/media.js";
import {
  imageLoadResults,
  notifyImageResults,
  notifyStylesheetResults,
  onImageInserted,
  pendingImageReloads,
} from "../src/element/load-events.js";
import { templateOfContent } from "../src/registries.js";
import { elementFor } from "../src/state.js";
import {
  FakeDom,
  eventCounter,
  flushTimers,
  resetTestDom,
  thrownCode,
  thrownName,
} from "./media-dom-harness.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));
const current = vi.hoisted(() => ({ url: "" }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    getCurrentUrl: () => current.url,
    getDocumentUrl: () => current.url,
  };
});

const fakeDom = new FakeDom();
let dom: ReturnType<typeof resetTestDom>;
let body: HTMLElement;

beforeEach(() => {
  dom = resetTestDom(fakeDom, { holder, current, scopedQueries: true });
  body = dom.makeElement("body");
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(0, body._id);
  Reflect.set(globalThis, "matchMedia", (query: unknown) => ({
    matches:
      String(query ?? "")
        .trim()
        .toLowerCase() !== "not all",
    media: String(query ?? ""),
  }));
});

afterEach(async () => {
  await flushTimers();
  await flushTimers();
  Reflect.deleteProperty(globalThis, "matchMedia");
  Reflect.deleteProperty(globalThis, "innerWidth");
  Reflect.deleteProperty(globalThis, "innerHeight");
});

function elementOf<T>(tag: string, Ctor: new (...args: never[]) => T): T {
  const el = dom.makeElement(tag);
  if (!(el instanceof Ctor)) throw new Error(`expected ${tag} element`);
  return el;
}

const audio = () => elementOf("audio", HTMLAudioElement);
const video = () => elementOf("video", HTMLVideoElement);
const image = () => elementOf("img", HTML_ELEMENT_INTERFACES.HTMLImageElement);
const iframe = () => elementOf("iframe", HTML_ELEMENT_INTERFACES.HTMLIFrameElement);
const table = () => elementOf("table", HTML_ELEMENT_INTERFACES.HTMLTableElement);

function elementById(id: number): Element {
  const el = elementFor(id);
  if (!el) throw new Error(`expected node ${id} to be an element`);
  return el;
}

function callMethod(target: object, name: string, args: readonly unknown[] = []): unknown {
  const fn: unknown = Reflect.get(target, name);
  if (typeof fn !== "function") throw new Error(`${name} is not a method`);
  return Reflect.apply(fn, target, args);
}

function decodeOf(target: object): Promise<void> {
  const result = callMethod(target, "decode");
  if (!(result instanceof Promise)) throw new Error("decode did not return a promise");
  return result;
}

function ownDescriptor(target: object, key: string): PropertyDescriptor {
  const descriptor = Object.getOwnPropertyDescriptor(target, key);
  if (!descriptor) throw new Error(`${key} is not an own property`);
  return descriptor;
}

function getterOf(target: object, key: string): (receiver: unknown) => unknown {
  const get = ownDescriptor(target, key).get;
  if (typeof get !== "function") throw new Error(`${key} has no getter`);
  return (receiver) => Reflect.apply(get, receiver, []);
}

function expectAccessor(target: object, key: string, hasSetter = true): void {
  const descriptor = ownDescriptor(target, key);
  expect(typeof descriptor.get, key).toBe("function");
  expect(descriptor.set === undefined, key).toBe(!hasSetter);
  expect(descriptor.enumerable, key).toBe(true);
}

function expectTypeError(fn: () => unknown, message?: RegExp): void {
  expect(fn).toThrow(TypeError);
  if (message) expect(fn).toThrow(message);
}

function constructIllegally(Ctor: abstract new (...args: never[]) => unknown): unknown {
  return Reflect.construct(Ctor, []);
}

describe("media interfaces and playback state", () => {
  it("chains media interfaces and exposes members, constants and empty track lists", () => {
    expect(Object.getPrototypeOf(HTMLAudioElement)).toBe(HTMLMediaElement);
    expect(Object.getPrototypeOf(HTMLVideoElement.prototype)).toBe(HTMLMediaElement.prototype);
    expect(Object.getPrototypeOf(HTMLMediaElement)).toBe(HTMLElement);
    expect(Object.getPrototypeOf(HTMLMediaElement.prototype)).toBe(HTMLElement.prototype);
    for (const Ctor of [HTMLMediaElement, HTMLAudioElement, HTMLVideoElement]) {
      expectTypeError(() => constructIllegally(Ctor));
    }
    const videoEl = video();
    for (const tracks of [videoEl.audioTracks, videoEl.videoTracks]) {
      expect(tracks.length).toBe(0);
      expect(tracks.getTrackById("x")).toBeNull();
    }
    for (const key of [
      "getStartDate",
      "preservesPitch",
      "srcObject",
      "buffered",
      "played",
      "error",
    ]) {
      expect(Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, key), key).toBeDefined();
    }
    for (const ranges of [videoEl.buffered, videoEl.seekable, videoEl.played]) {
      expect(ranges).toBeInstanceOf(TimeRanges);
      expect(ranges.length).toBe(0);
      expect(thrownName(() => ranges.start(0))).toBe("IndexSizeError");
    }
  });

  it("keeps muted, volume, rate and currentTime state and queues their events", async () => {
    const element = audio();
    expect(element.muted).toBe(false);
    element.setAttribute("muted", "");
    expect(element.muted).toBe(true);
    element.removeAttribute("muted");
    element.muted = true;
    expect(element.hasAttribute("muted")).toBe(false);
    element.setAttribute("muted", "");
    element.muted = false;
    expect(element.muted).toBe(false);
    // Let the volumechange tasks from the writes above run before counting.
    await flushTimers();
    const volumeCount = eventCounter(element, "volumechange");
    element.muted = true;
    await Promise.resolve();
    expect(volumeCount()).toBe(0);
    await flushTimers();
    expect(volumeCount()).toBe(1);
    element.muted = true;
    await flushTimers();
    expect(volumeCount()).toBe(1);

    const volume = audio();
    for (const value of [0, 0.5, 1]) {
      volume.volume = value;
      expect(volume.volume).toBe(value);
    }
    for (const value of [-0.01, 1.01]) {
      expect(
        thrownName(() => {
          volume.volume = value;
        }),
      ).toBe("IndexSizeError");
      expect(
        thrownCode(() => {
          volume.volume = value;
        }),
      ).toBe(1);
    }
    expectTypeError(() => {
      volume.volume = NaN;
    });
    const rateCount = eventCounter(volume, "ratechange");
    volume.playbackRate = 2;
    volume.defaultPlaybackRate = 0.5;
    await flushTimers();
    expect(rateCount()).toBe(2);
    volume.load();
    expect(volume.playbackRate).toBe(0.5);

    const time = video();
    time.currentTime = 12;
    expect(time.currentTime).toBe(12);
    expectTypeError(() => {
      time.currentTime = Infinity;
    });
    for (const name of ["loop", "autoplay", "controls"] as const) {
      time[name] = true;
      expect(time[name]).toBe(true);
      expect(time.hasAttribute(name)).toBe(true);
    }
    time.crossOrigin = "use-credentials";
    expect(time.crossOrigin).toBe("use-credentials");
    time.crossOrigin = null;
    expect(time.crossOrigin).toBeNull();
  });

  it("keeps srcObject, preservesPitch, VTTCue and text track state", async () => {
    const element = video();
    expect(element.preservesPitch).toBe(true);
    element.preservesPitch = false;
    expect(element.preservesPitch).toBe(false);
    const stream = {};
    element.srcObject = stream;
    expect(element.srcObject).toBe(stream);
    const objectHolder: { srcObject: unknown } = element;
    expectTypeError(() => {
      objectHolder.srcObject = "bad";
    }, /not an object or null/);
    expectTypeError(() => Reflect.construct(VTTCue, [0, 1]), /3 arguments required/);
    const cue = new VTTCue(0, 1, "hello");
    expect(cue.getCueAsHTML().textContent).toBe("hello");
    expect(
      thrownName(() => {
        cue.position = 101;
      }),
    ).toBe("IndexSizeError");
    expect(
      thrownName(() => {
        cue.size = -1;
      }),
    ).toBe("IndexSizeError");
    const track = element.addTextTrack("subtitles", "label", "en");
    const count = eventCounter(element.textTracks, "change");
    track.mode = "showing";
    await flushTimers();
    expect(count()).toBe(1);
    Reflect.set(track, "mode", "invalid");
    expect(Reflect.get(track, "mode")).toBe("showing");
    const addCue: unknown = Reflect.get(track, "addCue");
    if (typeof addCue !== "function") throw new Error("addCue is not a method");
    Reflect.apply(addCue, track, [new VTTCue(0, 2, "first")]);
    await element.play();
    element.currentTime = 1;
    expect(track.activeCues?.length).toBe(1);
  });

  it("keeps TimeRanges and MediaError unconstructible with WebIDL members", () => {
    for (const key of ["start", "end"]) {
      expect(Reflect.get(TimeRanges.prototype, key)).toHaveLength(1);
    }
    expectTypeError(() => constructIllegally(TimeRanges));
    expectTypeError(() => Reflect.apply(TimeRanges.prototype.start, video().buffered, []));
    expectTypeError(() => getterOf(TimeRanges.prototype, "length")({}));
    for (const [name, value] of [
      ["MEDIA_ERR_ABORTED", 1],
      ["MEDIA_ERR_NETWORK", 2],
      ["MEDIA_ERR_DECODE", 3],
      ["MEDIA_ERR_SRC_NOT_SUPPORTED", 4],
    ] as const) {
      expect(Reflect.get(MediaError, name)).toBe(value);
      expect(Reflect.get(MediaError.prototype, name)).toBe(value);
    }
    expectAccessor(MediaError.prototype, "code", false);
    expectAccessor(MediaError.prototype, "message", false);
    expectTypeError(() => constructIllegally(MediaError));
    expectTypeError(() => getterOf(MediaError.prototype, "code")({}));
    expect(MEDIA_IDL_INTERFACES).toEqual({ MediaError, TimeRanges });
  });
});

describe("image selection, loading and embedded elements", () => {
  it("selects srcset and picture candidates using sizes and matchMedia", () => {
    for (const srcset of ["", ",", ",,,"]) {
      const el = image();
      el.setAttribute("srcset", srcset);
      expect(el.currentSrc, srcset).toBe("");
    }
    for (const [srcset, sizes, expected] of [
      ["data:,a 100w, data:,b 500w, data:,c 1200w", "400px", "data:,b"],
      ["data:,a 1x, data:,b 2x", null, "data:,b"],
      ["data:,a 1w 1h", "1px", "data:,a"],
      ["data:,a 800w, data:,b 1200w", "calc(1000px - 100px - 200px)", "data:,a"],
      ["data:,a 50w, data:,b 800w", "calc(100px - 200px + 300px)", "data:,b"],
      ["data:,a 800w, data:,b 1200w", "calc(1000px - calc(100px + 200px))", "data:,a"],
    ] as const) {
      const el = image();
      el.setAttribute("srcset", srcset);
      if (sizes) el.setAttribute("sizes", sizes);
      expect(el.currentSrc, `${srcset} / ${sizes}`).toBe(expected);
    }
    for (const [srcset, expected] of [
      ["data:,a -1x , data:,b", "data:,b"],
      ["data:,a 0w , data:,b", "data:,b"],
      ["data:,a 1x 2x , data:,b", "data:,b"],
      ["//[, /images/red.png", "//["],
    ] as const) {
      const el = image();
      el.setAttribute("srcset", srcset);
      expect(el.currentSrc, srcset).toBe(expected);
    }
    const fallback = image();
    fallback.setAttribute("src", "data:,src");
    expect(fallback.currentSrc).toBe("data:,src");

    const picture = dom.makeElement("picture");
    for (const attrs of [
      { media: "not all", srcset: "data:,a" },
      { type: "image/avif", srcset: "data:,bad" },
      { media: "all", srcset: "data:,b 100w, data:,c 300w" },
    ]) {
      const source = dom.makeElement("source");
      for (const [name, value] of Object.entries(attrs)) source.setAttribute(name, value);
      picture.appendChild(source);
    }
    const pictureImage = image();
    pictureImage.setAttribute("src", "data:,d");
    pictureImage.setAttribute("sizes", "150px");
    picture.appendChild(pictureImage);
    expect(pictureImage.currentSrc).toBe("data:,c");

    const base = "https://example.com/dir/page.html";
    const baseElement = dom.makeElement("base");
    baseElement.setAttribute("href", base);
    body.appendChild(baseElement);
    const baseImage = image();
    baseImage.setAttribute("srcset", "\x0Bdata:,a\x0B1x");
    expect(baseImage.currentSrc).toBe(new URL("\x0Bdata:,a\x0B1x", base).href);
  });

  it("rejects decode on request change or inert documents", async () => {
    const el = image();
    fakeDom.pendingImages.add(el._id);
    el.setAttribute("src", "https://example.com/a.png");
    const first = decodeOf(el);
    el.setAttribute("src", "https://example.com/b.png");
    await expect(first).rejects.toMatchObject({ name: "EncodingError" });
    const second = decodeOf(el);
    fakeDom.loadedImages.add(el._id);
    notifyImageResults([el._id], true);
    await expect(second).resolves.toBeUndefined();
    const removed = image();
    fakeDom.pendingImages.add(removed._id);
    removed.setAttribute("src", "https://example.com/a.png");
    const pending = decodeOf(removed);
    removed.removeAttribute("src");
    await expect(pending).rejects.toMatchObject({ name: "EncodingError" });
    const doc = dom.page.implementation.createHTMLDocument("");
    const inert = doc.createElement("img");
    const events: string[] = [];
    inert.addEventListener("load", () => events.push("load"));
    inert.setAttribute("src", "data:,x");
    await expect(decodeOf(inert)).rejects.toMatchObject({ name: "EncodingError" });
    await flushTimers();
    expect(events).toEqual([]);
  });

  it("fires load for a connected image", async () => {
    const el = image();
    fakeDom.loadedImages.add(el._id);
    body.appendChild(el);
    const events: string[] = [];
    el.addEventListener("load", () => events.push("load"));
    el.setAttribute("src", "data:,connected");
    await flushTimers();
    expect(events).toEqual(["load"]);
  });

  it("fires load for a detached image created like new Image()", async () => {
    const el = image();
    fakeDom.loadedImages.add(el._id);
    const events: string[] = [];
    el.addEventListener("load", () => events.push("load"));
    el.setAttribute("src", "data:,detached");
    await flushTimers();
    expect(events).toEqual(["load"]);
  });

  it("fires nothing for an image in template content", async () => {
    const fragment = dom.page.createDocumentFragment();
    templateOfContent.set(fragment._id, 0);
    const el = image();
    fakeDom.loadedImages.add(el._id);
    fragment.appendChild(el);
    const events: string[] = [];
    el.addEventListener("load", () => events.push("load"));
    el.setAttribute("src", "data:,template");
    await flushTimers();
    expect(events).toEqual([]);
  });

  it("defers disconnected lazy images", async () => {
    const lazy = image();
    fakeDom.loadedImages.add(lazy._id);
    lazy.setAttribute("loading", "lazy");
    const events: string[] = [];
    lazy.addEventListener("load", () => events.push("load"));
    lazy.setAttribute("src", "data:,lazy");
    await flushTimers();
    expect(events).toEqual([]);
    expect(lazy.complete).toBe(false);
  });

  it("invalidates only on CORS, referrer policy, sizes or srcset state changes", () => {
    function settledImage(): InstanceType<typeof HTML_ELEMENT_INTERFACES.HTMLImageElement> {
      const el = image();
      fakeDom.pendingImages.add(el._id);
      el.setAttribute("src", "https://example.com/a.png");
      fakeDom.loadedImages.add(el._id);
      notifyImageResults([el._id], true);
      return el;
    }
    const cors = settledImage();
    cors.setAttribute("crossorigin", "anonymous");
    expect(imageLoadResults.has(cors._id)).toBe(false);
    const referrer = settledImage();
    referrer.setAttribute("referrerpolicy", "no-referrer");
    expect(imageLoadResults.has(referrer._id)).toBe(false);
    const sized = settledImage();
    sized.setAttribute("sizes", "100px");
    expect(imageLoadResults.has(sized._id)).toBe(false);
    fakeDom.loadedImages.add(sized._id);
    notifyImageResults([sized._id], true);
    sized.setAttribute("srcset", "https://example.com/a.png 2x");
    expect(imageLoadResults.has(sized._id)).toBe(false);
    const lazy = image();
    lazy.setAttribute("loading", "lazy");
    lazy.setAttribute("src", "https://example.com/a.png");
    expect(pendingImageReloads.has(lazy._id)).toBe(true);
    onImageInserted(lazy);
    expect(pendingImageReloads.has(lazy._id)).toBe(true);
  });

  it("validates table row and cell deletion and cellIndex", () => {
    const el = table();
    const row = dom.makeElement("tr");
    expectTypeError(() => callMethod(el, "deleteRow"));
    expectTypeError(() => callMethod(row, "deleteCell"));
    expect(thrownName(() => callMethod(el, "deleteRow", [0]))).toBe("IndexSizeError");
    const htmlRow = elementById(fakeDom.createNamedElement("tr", "tr", HTML_NS));
    const svgCell = dom.page.createElementNS(SVG_NS, "td");
    const cell = elementById(fakeDom.createNamedElement("td", "td", HTML_NS));
    htmlRow.appendChild(svgCell);
    htmlRow.appendChild(cell);
    expect(Reflect.get(cell, "cellIndex")).toBe(0);
  });

  it("validates table caption, tHead and tFoot setters", () => {
    const el = table();
    const caption = {
      nodeType: ELEMENT_NODE,
      namespaceURI: HTML_NS,
      localName: "caption",
      _id: fakeDom.createNamedElement("CAPTION", "caption", HTML_NS),
    };
    Reflect.set(el, "caption", caption);
    expect(el.caption?.localName).toBe("caption");
    expectTypeError(() => Reflect.set(el, "caption", dom.makeElement("div")));
    expect(thrownName(() => Reflect.set(el, "tHead", dom.makeElement("tbody")))).toBe(
      "HierarchyRequestError",
    );
    const head = dom.makeElement("thead");
    const foot = dom.makeElement("tfoot");
    Reflect.set(el, "tHead", head);
    Reflect.set(el, "tFoot", foot);
    expect(el.tHead).toBe(head);
    Reflect.set(el, "caption", null);
    expect(el.caption).toBeNull();
  });

  it("reports iframe content slots only while connected", () => {
    const el = iframe();
    const doc = { contentType: "text/html" };
    const win = { name: "child" };
    Reflect.set(el, "__ks_iframeContentDocument", doc);
    Reflect.set(el, "__ks_iframeContentWindow", win);
    expect(el.contentDocument).toBeNull();
    body.appendChild(el);
    expect(el.contentDocument).toBe(doc);
  });

  it("reports iframe SVG documents only for SVG content", () => {
    const el = iframe();
    body.appendChild(el);
    const svg = { contentType: "image/svg+xml; charset=utf-8" };
    Reflect.set(el, "__ks_iframeContentDocument", svg);
    expect(el.getSVGDocument()).toBe(svg);
    const svgRoot = {
      contentType: "text/html",
      documentElement: { localName: "svg", namespaceURI: SVG_NS },
    };
    Reflect.set(el, "__ks_iframeContentDocument", svgRoot);
    expect(el.getSVGDocument()).toBe(svgRoot);
    const htmlRoot = {
      contentType: "text/html",
      documentElement: { localName: "svg", namespaceURI: HTML_NS },
    };
    Reflect.set(el, "__ks_iframeContentDocument", htmlRoot);
    expect(el.getSVGDocument()).toBeNull();
  });

  it("notifies stylesheet results for case-insensitive rels and ignores other links", () => {
    const link = dom.makeElement("link");
    link.setAttribute("rel", "STYLESHEET");
    link.setAttribute("href", "https://example.com/a.css");
    body.appendChild(link);
    const events: string[] = [];
    link.addEventListener("load", () => events.push("load"));
    notifyStylesheetResults("https://example.com/a.css", true);
    expect(events).toEqual(["load"]);
    const other = dom.makeElement("link");
    other.setAttribute("rel", "preload");
    other.setAttribute("href", "https://example.com/a.css");
    body.appendChild(other);
    notifyStylesheetResults("https://example.com/a.css", true);
    expect(events).toEqual(["load"]);
  });
});

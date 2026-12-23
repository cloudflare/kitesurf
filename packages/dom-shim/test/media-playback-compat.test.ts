// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers media playback state and event tasks, WebIDL range checks, TimeRanges
// normalization, MediaError state, and text-track change events. The wasm tree
// is faked the way test/html-table-embedded-compat.test.ts fakes it.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import { DocumentFragmentImpl, makeHtmlCollection, makeNodeList } from "../src/collections.js";
import { InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import {
  HTMLAudioElement,
  HTMLMediaElement,
  HTMLVideoElement,
  MediaError,
  TimeRanges,
} from "../src/element/media.js";
import {
  cancelPendingMediaTasksFor,
  createNormalizedTimeRanges,
  createValidatedMediaError,
  installMediaPlaybackCompat,
  setMediaError,
} from "../src/media-playback-compat.js";
import { cache, fragmentIds, resetRegistries } from "../src/registries.js";
import {
  setDocumentImpl,
  setMakeHtmlCollection,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setWindowObj,
  setWindowProxy,
} from "../src/state.js";
import {
  CommentNode,
  GenericNode,
  TextNode,
  type KsEventTarget,
  type NodeBase,
  type WrapperInfo,
} from "../src/node-base.js";
import { installWindow } from "../src/window.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
  };
});

interface FakeNode {
  nodeType: number;
  nodeName: string;
  localName: string;
  nodeValue: string;
  parent: number;
  childIds: number[];
  attributes: string[];
}

// The wasm surface media tests touch: identities, attributes, children and the
// create calls getCueAsHTML makes.
class FakeDom {
  nodes: FakeNode[] = [];

  constructor() {
    this.reset();
  }

  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
  }

  private node(nodeType: number, nodeName: string, localName: string, nodeValue = ""): FakeNode {
    return { nodeType, nodeName, localName, nodeValue, parent: -1, childIds: [], attributes: [] };
  }

  nodeInfo(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }

  nodeIdentity(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }

  attributeList(id: number): { attributes: string[]; attributeNamespaces: string[] } {
    return { attributes: this.nodes[id]?.attributes ?? [], attributeNamespaces: [] };
  }

  childIds(id: number): number[] {
    return this.nodes[id]?.childIds.slice() ?? [];
  }

  childCount(id: number): number {
    return this.nodes[id]?.childIds.length ?? 0;
  }

  childIdAt(id: number, index: number): number {
    return this.nodes[id]?.childIds[index] ?? -1;
  }

  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }

  shadowRootId(): number {
    return -1;
  }

  assignedSlotOf(): number {
    return -1;
  }

  getElementById(): number {
    return -1;
  }

  textContent(id: number): string {
    const node = this.nodes[id];
    if (!node) return "";
    if (node.nodeType === TEXT_NODE) return node.nodeValue;
    let out = "";
    for (const child of node.childIds) out += this.textContent(child);
    return out;
  }

  querySelector(): number {
    return -1;
  }

  querySelectorAll(): number[] {
    return [];
  }

  querySelectorAllInSubtree(): number[] {
    return [];
  }

  insertedResourceDescendants(): number[] {
    return [];
  }

  descendantsOf(): number[] {
    return [];
  }

  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
  }

  createElementNS(ns: string, localName: string): number {
    return this.push(this.node(ELEMENT_NODE, localName.toUpperCase(), localName));
  }

  createTextNode(text: string): number {
    return this.push(this.node(TEXT_NODE, "#text", "", text));
  }

  createComment(data: string): number {
    return this.push(this.node(COMMENT_NODE, "#comment", "", data));
  }

  createDocumentFragment(): number {
    return this.push(this.node(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""));
  }

  setAttribute(id: number, name: string, value: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    const at = node.attributes.indexOf(name);
    if (at < 0) node.attributes.push(name, value);
    else node.attributes[at + 1] = value;
    return true;
  }

  removeAttribute(id: number, name: string): boolean {
    const node = this.nodes[id];
    if (!node) return true;
    const at = node.attributes.indexOf(name);
    if (at < 0) return true;
    node.attributes.splice(at, 2);
    return true;
  }

  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
    childNode.parent = parent;
  }

  insertBeforeNode(parent: number, child: number, reference: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    const at = reference > 0 ? parentNode.childIds.indexOf(reference) : -1;
    if (at < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(at, 0, child);
    childNode.parent = parent;
  }

  removeNode(id: number): void {
    this.detach(id);
  }

  deepCloneNode(id: number): number {
    return id;
  }

  fastpathMarkSpecial(): void {}

  private push(node: FakeNode): number {
    this.nodes.push(node);
    return this.nodes.length - 1;
  }

  private detach(id: number): void {
    const node = this.nodes[id];
    if (!node || node.parent < 0) return;
    const siblings = this.nodes[node.parent]?.childIds;
    if (siblings) {
      const index = siblings.indexOf(id);
      if (index >= 0) siblings.splice(index, 1);
    }
    node.parent = -1;
  }
}

const fakeDom = new FakeDom();
let page: DocumentImpl;
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  if (id === 0) return page;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE && fragmentIds.has(id)) {
    node = new DocumentFragmentImpl(id, info);
  } else if (info.nodeType === ELEMENT_NODE) {
    const Cls = resolveElementClass(info.localName, declaredElementNamespace(id, info));
    node = new Cls(id, info, InternalElementCtorToken);
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else if (info.nodeType === DOCUMENT_FRAGMENT_NODE) {
    node = new DocumentFragmentImpl(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  cache.set(id, node);
  return node;
}

beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  holder.dom = fakeDom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeNodeList(makeNodeList);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const built = installWindow(page);
  setWindowObj(built.windowObj);
  setWindowProxy(built.window);
});

afterEach(async () => {
  await flushTimers();
  await flushTimers();
});

const compatGlobals: Record<string, unknown> = {};
const installed = installMediaPlaybackCompat({ globalTarget: compatGlobals });
const CompatVTTCue = installed.VTTCue;

function flushTimers(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function audio(): HTMLAudioElement {
  const element = page.createElement("audio");
  if (!(element instanceof HTMLAudioElement)) throw new Error("expected an audio element");
  return element;
}

function video(): HTMLVideoElement {
  const element = page.createElement("video");
  if (!(element instanceof HTMLVideoElement)) throw new Error("expected a video element");
  return element;
}

function eventCounter(target: KsEventTarget, type: string): () => number {
  let count = 0;
  target.addEventListener(type, () => {
    count++;
  });
  return () => count;
}

// addCue's parameter type is the module-private TextTrackCue class, so the
// compat cue reaches it through the member the track actually exposes.
function addCue(track: object, cue: object): void {
  const add: unknown = Reflect.get(track, "addCue");
  if (typeof add !== "function") throw new Error("addCue is not a method");
  Reflect.apply(add, track, [cue]);
}

function thrownName(fn: () => unknown): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

function thrownCode(fn: () => unknown): number {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.code : -1;
  }
  throw new Error("expected the call to throw");
}

describe("muted and defaultMuted", () => {
  it("defaults to false and follows the muted attribute before script assigns", () => {
    const element = audio();
    expect(element.muted).toBe(false);
    element.setAttribute("muted", "");
    expect(element.muted).toBe(true);
    element.removeAttribute("muted");
    expect(element.muted).toBe(false);
    element.defaultMuted = true;
    expect(element.muted).toBe(true);
    expect(element.hasAttribute("muted")).toBe(true);
    element.defaultMuted = false;
    expect(element.muted).toBe(false);
  });

  it("never mutates the muted content attribute from the muted setter", () => {
    const element = audio();
    element.muted = true;
    expect(element.hasAttribute("muted")).toBe(false);
    element.muted = false;
    expect(element.hasAttribute("muted")).toBe(false);
    element.setAttribute("muted", "");
    element.muted = false;
    expect(element.hasAttribute("muted")).toBe(true);
    expect(element.muted).toBe(false);
  });

  it("latches the override after the first assignment, even to false", () => {
    const element = audio();
    element.muted = false;
    element.setAttribute("muted", "");
    expect(element.muted).toBe(false);
    element.removeAttribute("muted");
    expect(element.muted).toBe(false);
    element.muted = true;
    element.removeAttribute("muted");
    expect(element.muted).toBe(true);
    element.setAttribute("muted", "");
    expect(element.muted).toBe(true);
  });

  it("preserves muted across load", () => {
    const element = audio();
    element.muted = true;
    element.load();
    expect(element.muted).toBe(true);
    element.setAttribute("muted", "");
    element.muted = false;
    element.load();
    expect(element.muted).toBe(false);
  });

  it("queues volumechange as a macrotask only when muted changes", async () => {
    const element = audio();
    const count = eventCounter(element, "volumechange");
    element.muted = true;
    expect(count()).toBe(0);
    await Promise.resolve();
    expect(count()).toBe(0);
    await flushTimers();
    expect(count()).toBe(1);

    element.muted = true;
    await flushTimers();
    expect(count()).toBe(1);

    element.muted = false;
    await flushTimers();
    expect(count()).toBe(2);
  });

  it("fires no volumechange for muted attribute or defaultMuted changes", async () => {
    const element = audio();
    const count = eventCounter(element, "volumechange");
    element.setAttribute("muted", "");
    element.removeAttribute("muted");
    element.defaultMuted = true;
    element.defaultMuted = false;
    await flushTimers();
    expect(count()).toBe(0);
  });
});

describe("volume", () => {
  it("defaults to 1 and accepts the inclusive range", () => {
    const element = audio();
    expect(element.volume).toBe(1);
    for (const value of [0, 0.5, 1]) {
      element.volume = value;
      expect(element.volume).toBe(value);
    }
  });

  it("normalizes negative zero", () => {
    const element = audio();
    element.volume = -0;
    expect(Object.is(element.volume, -0)).toBe(false);
    expect(element.volume).toBe(0);
  });

  it("rejects out-of-range volumes with IndexSizeError and keeps the value", async () => {
    const element = audio();
    const count = eventCounter(element, "volumechange");
    element.volume = 0.5;
    await flushTimers();
    expect(count()).toBe(1);
    for (const value of [-0.01, 1.01]) {
      expect(() => {
        element.volume = value;
      }).toThrow(DOMException);
      expect(
        thrownName(() => {
          element.volume = value;
        }),
      ).toBe("IndexSizeError");
      expect(
        thrownCode(() => {
          element.volume = value;
        }),
      ).toBe(1);
      expect(element.volume).toBe(0.5);
    }
    await flushTimers();
    expect(count()).toBe(1);
  });

  it("rejects non-finite volumes with TypeError", () => {
    const element = audio();
    for (const value of [NaN, Infinity, -Infinity]) {
      expect(() => {
        element.volume = value;
      }).toThrow(TypeError);
    }
    expect(element.volume).toBe(1);
  });

  it("queues one volumechange per rapid change and none for the same value", async () => {
    const element = audio();
    const count = eventCounter(element, "volumechange");
    element.volume = element.volume;
    await flushTimers();
    expect(count()).toBe(0);
    for (const value of [0.1, 0.2, 0.3, 0.4]) element.volume = value;
    expect(count()).toBe(0);
    await flushTimers();
    expect(count()).toBe(4);
  });

  it("cancels queued volumechange on load or through the cancel helper", async () => {
    const element = audio();
    const count = eventCounter(element, "volumechange");
    element.muted = true;
    element.volume = 0.5;
    element.load();
    element.volume = 0.25;
    cancelPendingMediaTasksFor(element);
    await flushTimers();
    expect(count()).toBe(0);
  });
});

describe("playbackRate and defaultPlaybackRate", () => {
  it("defaults to 1 and stores zero, negative and fractional rates", () => {
    const element = audio();
    expect(element.playbackRate).toBe(1);
    expect(element.defaultPlaybackRate).toBe(1);
    for (const value of [0, -1, 0.5, 2.5]) {
      element.playbackRate = value;
      expect(element.playbackRate).toBe(value);
      element.defaultPlaybackRate = value;
      expect(element.defaultPlaybackRate).toBe(value);
    }
  });

  it("queues ratechange as a macrotask, not synchronously or in a microtask", async () => {
    const element = audio();
    const count = eventCounter(element, "ratechange");
    element.playbackRate = 2;
    expect(count()).toBe(0);
    await Promise.resolve();
    expect(count()).toBe(0);
    await flushTimers();
    expect(count()).toBe(1);
  });

  it("fires no ratechange for the same value", async () => {
    const element = audio();
    const count = eventCounter(element, "ratechange");
    element.playbackRate = 1;
    element.defaultPlaybackRate = 1;
    await flushTimers();
    expect(count()).toBe(0);
  });

  it("rejects non-finite rates with TypeError", () => {
    const element = audio();
    expect(() => {
      element.playbackRate = NaN;
    }).toThrow(TypeError);
    expect(() => {
      element.defaultPlaybackRate = -Infinity;
    }).toThrow(TypeError);
  });

  it("resets playbackRate to defaultPlaybackRate on load", () => {
    const element = audio();
    element.playbackRate = 2;
    element.defaultPlaybackRate = 0.5;
    element.load();
    expect(element.playbackRate).toBe(0.5);
    expect(element.defaultPlaybackRate).toBe(0.5);
  });
});

describe("currentTime and the remaining reflections", () => {
  it("stores the default playback start position while HAVE_NOTHING", () => {
    const element = video();
    expect(element.currentTime).toBe(0);
    expect(element.readyState).toBe(0);
    element.currentTime = Number.MAX_VALUE;
    expect(element.currentTime).toBe(Number.MAX_VALUE);
    expect(element.seeking).toBe(false);
  });

  it("rejects a non-finite currentTime with TypeError", () => {
    const element = video();
    for (const value of [NaN, Infinity, -Infinity]) {
      expect(() => {
        element.currentTime = value;
      }).toThrow(TypeError);
    }
    expect(element.currentTime).toBe(0);
  });

  it("defaults preservesPitch to true and stores the boolean", () => {
    const element = video();
    expect(element.preservesPitch).toBe(true);
    element.preservesPitch = false;
    expect(element.preservesPitch).toBe(false);
  });

  it("reflects loop, autoplay and controls as booleans", () => {
    const element = video();
    for (const name of ["loop", "autoplay", "controls"] as const) {
      expect(element[name]).toBe(false);
      element[name] = true;
      expect(element[name]).toBe(true);
      expect(element.hasAttribute(name)).toBe(true);
      element[name] = false;
      expect(element[name]).toBe(false);
      expect(element.hasAttribute(name)).toBe(false);
    }
  });

  it("reflects crossOrigin with the CORS settings matrix", () => {
    const element = video();
    expect(element.crossOrigin).toBeNull();
    element.crossOrigin = "";
    expect(element.crossOrigin).toBe("anonymous");
    element.crossOrigin = "foo";
    expect(element.crossOrigin).toBe("anonymous");
    expect(element.getAttribute("crossorigin")).toBe("foo");
    element.crossOrigin = "ANONYMOUS";
    expect(element.crossOrigin).toBe("anonymous");
    element.crossOrigin = "use-credentials";
    expect(element.crossOrigin).toBe("use-credentials");
    element.crossOrigin = null;
    expect(element.crossOrigin).toBeNull();
    expect(element.hasAttribute("crossorigin")).toBe(false);
  });
});

describe("TimeRanges", () => {
  it("sorts and merges overlapping and adjacent ranges", () => {
    const ranges = createNormalizedTimeRanges([
      [20, 30],
      [0, 5],
      [4, 10],
      [10, 15],
      [40, 50],
    ]);
    expect(ranges.length).toBe(3);
    expect(ranges.start(0)).toBe(0);
    expect(ranges.end(0)).toBe(15);
    expect(ranges.start(1)).toBe(20);
    expect(ranges.end(1)).toBe(30);
    expect(ranges.start(2)).toBe(40);
  });

  it("rejects inverted and non-finite ranges", () => {
    expect(() => createNormalizedTimeRanges([[1, 0]])).toThrow(TypeError);
    expect(() => createNormalizedTimeRanges([[NaN, 1]])).toThrow(TypeError);
    expect(() => createNormalizedTimeRanges([[0, Infinity]])).toThrow(TypeError);
  });

  it("enforces arity, bounds and the legacy IndexSizeError code", () => {
    const empty = createNormalizedTimeRanges([]);
    expect(() => Reflect.apply(TimeRanges.prototype.start, empty, [])).toThrow(TypeError);
    expect(thrownName(() => empty.start(0))).toBe("IndexSizeError");
    expect(thrownCode(() => empty.end(-1))).toBe(1);
    expect(() => Reflect.apply(TimeRanges.prototype.end, {}, [])).toThrow(TypeError);
  });
});

describe("MediaError", () => {
  it("keeps the four constants on the interface and prototype", () => {
    const constants: ReadonlyArray<readonly [string, number]> = [
      ["MEDIA_ERR_ABORTED", 1],
      ["MEDIA_ERR_NETWORK", 2],
      ["MEDIA_ERR_DECODE", 3],
      ["MEDIA_ERR_SRC_NOT_SUPPORTED", 4],
    ];
    for (const [name, value] of constants) {
      for (const target of [MediaError, MediaError.prototype]) {
        expect(Reflect.get(target, name)).toBe(value);
      }
    }
    expect(createValidatedMediaError(3, "corrupt").code).toBe(3);
    expect(() => createValidatedMediaError(1.5)).toThrow(TypeError);
  });

  it("surfaces a stored MediaError and clears it on load", () => {
    const element = video();
    expect(Reflect.get(element, "error")).toBeNull();
    setMediaError(element, 2, "network");
    const stored: unknown = Reflect.get(element, "error");
    expect(stored instanceof MediaError).toBe(true);
    if (stored instanceof MediaError) {
      expect(stored.code).toBe(2);
      expect(stored.message).toBe("network");
    }
    element.load();
    expect(Reflect.get(element, "error")).toBeNull();
    setMediaError(element, null);
    expect(Reflect.get(element, "error")).toBeNull();
  });
});

describe("TextTrack mode and VTTCue", () => {
  it("queues one change on textTracks when mode changes", async () => {
    const element = video();
    const track = element.addTextTrack("subtitles", "label", "en");
    const list = element.textTracks;
    const count = eventCounter(list, "change");
    track.mode = "showing";
    expect(count()).toBe(0);
    await Promise.resolve();
    expect(count()).toBe(0);
    await flushTimers();
    expect(count()).toBe(1);

    track.mode = "showing";
    await flushTimers();
    expect(count()).toBe(1);
  });

  it("ignores an invalid mode and fires no change", async () => {
    const element = video();
    const track = element.addTextTrack("subtitles", "label", "en");
    const count = eventCounter(element.textTracks, "change");
    Reflect.set(track, "mode", "invalid");
    await flushTimers();
    expect(Reflect.get(track, "mode")).toBe("hidden");
    expect(count()).toBe(0);
  });

  it("enforces the VTTCue constructor arity", () => {
    expect(() => Reflect.construct(CompatVTTCue, [0, 1])).toThrow(TypeError);
    expect(() => Reflect.construct(CompatVTTCue, [0, 1])).toThrow(/3 arguments required/);
    const cue = new CompatVTTCue(0, 1, "text");
    expect(cue).toBeInstanceOf(CompatVTTCue);
    expect(cue.startTime).toBe(0);
    expect(cue.endTime).toBe(1);
    expect(cue.text).toBe("text");
  });

  it("keeps the position and size range checks and getCueAsHTML", () => {
    const cue = new CompatVTTCue(0, 1, "hello");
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
    expect(cue.getCueAsHTML().textContent).toBe("hello");
  });

  it("activates cues from the updated currentTime after play", async () => {
    const element = video();
    const track = element.addTextTrack("subtitles", "label", "en");
    addCue(track, new CompatVTTCue(0, 2, "first"));
    await element.play();
    element.currentTime = 1;
    expect(track.activeCues?.length).toBe(1);
    element.currentTime = 2.5;
    expect(track.activeCues?.length).toBe(0);
  });
});

describe("installer contract", () => {
  it("is idempotent and installs the compat VTTCue on the global target", () => {
    const again = installMediaPlaybackCompat({ globalTarget: compatGlobals });
    expect(again.VTTCue).toBe(CompatVTTCue);
    expect(compatGlobals.VTTCue).toBe(CompatVTTCue);
    expect(Object.getOwnPropertyDescriptor(CompatVTTCue.prototype, "constructor")?.value).toBe(
      CompatVTTCue,
    );
  });

  it("rejects foreign receivers on the media accessors", () => {
    const descriptor = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "volume");
    const getter = descriptor?.get;
    const setter = descriptor?.set;
    if (typeof getter !== "function" || typeof setter !== "function") {
      throw new Error("volume has no accessors");
    }
    expect(() => Reflect.apply(getter, {}, [])).toThrow(TypeError);
    expect(() => Reflect.apply(getter, {}, [])).toThrow(/Illegal invocation/);
    expect(() => Reflect.apply(setter, {}, [0.5])).toThrow(/Illegal invocation/);
  });
});

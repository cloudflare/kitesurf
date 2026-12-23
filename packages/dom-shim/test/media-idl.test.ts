// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { ELEMENT_NODE } from "../src/constants.js";
import { HTMLElement, InternalElementCtorToken } from "../src/element/html-element.js";
import {
  AudioTrack,
  AudioTrackList,
  HTMLAudioElement,
  HTMLMediaElement,
  HTMLVideoElement,
  MEDIA_IDL_INTERFACES,
  MediaError,
  TimeRanges,
  VideoTrack,
  VideoTrackList,
  createAudioTrack,
  createMediaError,
  createTimeRanges,
  createVideoTrack,
} from "../src/element/media.js";
import { KsEventTarget, type WrapperInfo } from "../src/node-base.js";
import type * as Idl from "../src/idl/types.generated.js";

function mediaInfo(localName: string): WrapperInfo {
  return {
    nodeType: ELEMENT_NODE,
    nodeName: localName.toUpperCase(),
    localName,
    nodeValue: "",
  };
}

type ElementConstructor<T> = new (nodeId: number, info: WrapperInfo, token?: symbol) => T;

function makeElement<T>(Ctor: ElementConstructor<T>, localName: string): T {
  return new Ctor(1, mediaInfo(localName), InternalElementCtorToken);
}

// Calls a constructor with no arguments, the way script reaches the
// non-constructible interfaces and the token-only element constructors.
function constructIllegally<T>(Ctor: new (...args: never[]) => T): T {
  return new Ctor();
}

function callWithoutArguments(fn: Function, thisArg: unknown): unknown {
  return Reflect.apply(fn, thisArg, []);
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

function domExceptionName(fn: () => unknown): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  return "";
}

// The setter's WebIDL type is object|null, so the primitive rejections go
// through an unknown-typed holder instead of a type assertion.
function setSrcObject(target: HTMLMediaElement, value: unknown): void {
  const holder: { srcObject: unknown } = target;
  holder.srcObject = value;
}

describe("media element inheritance", () => {
  it("makes audio and video inherit HTMLMediaElement", () => {
    expect(Object.getPrototypeOf(HTMLAudioElement)).toBe(HTMLMediaElement);
    expect(Object.getPrototypeOf(HTMLAudioElement.prototype)).toBe(HTMLMediaElement.prototype);
    expect(Object.getPrototypeOf(HTMLVideoElement)).toBe(HTMLMediaElement);
    expect(Object.getPrototypeOf(HTMLVideoElement.prototype)).toBe(HTMLMediaElement.prototype);
    expect(Object.getPrototypeOf(HTMLMediaElement)).toBe(HTMLElement);
  });

  it("makes the track lists inherit KsEventTarget", () => {
    expect(Object.getPrototypeOf(AudioTrackList)).toBe(KsEventTarget);
    expect(Object.getPrototypeOf(AudioTrackList.prototype)).toBe(KsEventTarget.prototype);
    expect(Object.getPrototypeOf(VideoTrackList)).toBe(KsEventTarget);
    expect(Object.getPrototypeOf(VideoTrackList.prototype)).toBe(KsEventTarget.prototype);
  });

  it("reports instanceof across the media chain", () => {
    const video = makeElement(HTMLVideoElement, "video");
    const audio = makeElement(HTMLAudioElement, "audio");
    expect(video).toBeInstanceOf(HTMLVideoElement);
    expect(video).toBeInstanceOf(HTMLMediaElement);
    expect(video).toBeInstanceOf(HTMLElement);
    expect(audio).toBeInstanceOf(HTMLAudioElement);
    expect(audio).toBeInstanceOf(HTMLMediaElement);
    expect(audio).toBeInstanceOf(HTMLElement);
    expect(video.audioTracks).toBeInstanceOf(AudioTrackList);
    expect(video.videoTracks).toBeInstanceOf(VideoTrackList);
  });

  it("keeps the media constructors non-user-constructable", () => {
    expect(() => constructIllegally(HTMLMediaElement)).toThrow(TypeError);
    expect(() => constructIllegally(HTMLAudioElement)).toThrow(TypeError);
    expect(() => constructIllegally(HTMLVideoElement)).toThrow(TypeError);
    expect(() => constructIllegally(HTMLVideoElement)).toThrow(/Illegal constructor/);
  });
});

describe("HTMLMediaElement members", () => {
  it("owns the media members the IDL adds", () => {
    for (const key of [
      "getStartDate",
      "preservesPitch",
      "srcObject",
      "buffered",
      "seekable",
      "played",
      "audioTracks",
      "videoTracks",
      "error",
    ]) {
      expect(Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, key)).toBeDefined();
    }
    expect(Reflect.get(HTMLMediaElement.prototype, "getStartDate")).toHaveLength(0);
    expect(typeof ownDescriptor(HTMLMediaElement.prototype, "preservesPitch").get).toBe("function");
    expect(typeof ownDescriptor(HTMLMediaElement.prototype, "preservesPitch").set).toBe("function");
    expect(typeof ownDescriptor(HTMLMediaElement.prototype, "srcObject").get).toBe("function");
    expect(typeof ownDescriptor(HTMLMediaElement.prototype, "srcObject").set).toBe("function");
  });

  it("owns the video-only members on HTMLVideoElement", () => {
    const videoWidth = ownDescriptor(HTMLVideoElement.prototype, "videoWidth");
    expect(typeof videoWidth.get).toBe("function");
    expect(videoWidth.set).toBeUndefined();
    const videoHeight = ownDescriptor(HTMLVideoElement.prototype, "videoHeight");
    expect(typeof videoHeight.get).toBe("function");
    expect(videoHeight.set).toBeUndefined();
    for (const key of ["width", "height", "poster", "playsInline"]) {
      const descriptor = ownDescriptor(HTMLVideoElement.prototype, key);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
    }
  });

  it("keeps the media constants on HTMLMediaElement only", () => {
    const constants: ReadonlyArray<readonly [string, number]> = [
      ["NETWORK_EMPTY", 0],
      ["NETWORK_IDLE", 1],
      ["NETWORK_LOADING", 2],
      ["NETWORK_NO_SOURCE", 3],
      ["HAVE_NOTHING", 0],
      ["HAVE_METADATA", 1],
      ["HAVE_CURRENT_DATA", 2],
      ["HAVE_FUTURE_DATA", 3],
      ["HAVE_ENOUGH_DATA", 4],
    ];
    for (const [name, value] of constants) {
      for (const holder of [HTMLMediaElement, HTMLMediaElement.prototype]) {
        const descriptor = ownDescriptor(holder, name);
        expect(descriptor.value).toBe(value);
        expect(descriptor.writable).toBe(false);
        expect(descriptor.enumerable).toBe(true);
        expect(descriptor.configurable).toBe(false);
      }
      expect(Object.prototype.hasOwnProperty.call(HTMLVideoElement, name)).toBe(false);
      expect(Object.prototype.hasOwnProperty.call(HTMLAudioElement, name)).toBe(false);
      expect(Reflect.get(HTMLVideoElement, name)).toBe(value);
      expect(Reflect.get(HTMLAudioElement.prototype, name)).toBe(value);
    }
  });

  it("reports an unknown timeline offset from getStartDate", () => {
    const element = makeElement(HTMLVideoElement, "video");
    const started = element.getStartDate();
    expect(started).toBeInstanceOf(Date);
    expect(Number.isNaN(started.getTime())).toBe(true);
  });

  it("defaults preservesPitch to true and stores the boolean", () => {
    const element = makeElement(HTMLVideoElement, "video");
    expect(element.preservesPitch).toBe(true);
    element.preservesPitch = false;
    expect(element.preservesPitch).toBe(false);
    element.preservesPitch = true;
    expect(element.preservesPitch).toBe(true);
  });

  it("stores srcObject objects and rejects primitives", () => {
    const element = makeElement(HTMLVideoElement, "video");
    expect(element.srcObject).toBeNull();
    const stream = {};
    element.srcObject = stream;
    expect(element.srcObject).toBe(stream);
    element.srcObject = null;
    expect(element.srcObject).toBeNull();
    for (const primitive of ["bad", 123, true]) {
      expect(() => setSrcObject(element, primitive)).toThrow(TypeError);
    }
    expect(() => setSrcObject(element, "bad")).toThrow(/not an object or null/);
  });

  it("returns real TimeRanges for the playback ranges", () => {
    const element = makeElement(HTMLAudioElement, "audio");
    for (const ranges of [element.buffered, element.seekable, element.played]) {
      expect(ranges).toBeInstanceOf(TimeRanges);
      expect(ranges.length).toBe(0);
      expect(domExceptionName(() => ranges.start(0))).toBe("IndexSizeError");
    }
  });

  it("caches the audio and video track lists per element", () => {
    const video = makeElement(HTMLVideoElement, "video");
    expect(video.audioTracks).toBe(video.audioTracks);
    expect(video.videoTracks).toBe(video.videoTracks);
    const other = makeElement(HTMLVideoElement, "video");
    expect(other.audioTracks).not.toBe(video.audioTracks);
    expect(other.videoTracks).not.toBe(video.videoTracks);
  });

  it("reports zero video dimensions", () => {
    const video = makeElement(HTMLVideoElement, "video");
    expect(video.videoWidth).toBe(0);
    expect(video.videoHeight).toBe(0);
  });
});

describe("MediaError", () => {
  it("defines the four error constants on the interface and prototype", () => {
    const constants: ReadonlyArray<readonly [string, number]> = [
      ["MEDIA_ERR_ABORTED", 1],
      ["MEDIA_ERR_NETWORK", 2],
      ["MEDIA_ERR_DECODE", 3],
      ["MEDIA_ERR_SRC_NOT_SUPPORTED", 4],
    ];
    for (const [name, value] of constants) {
      for (const holder of [MediaError, MediaError.prototype]) {
        const descriptor = ownDescriptor(holder, name);
        expect(descriptor.value).toBe(value);
        expect(descriptor.writable).toBe(false);
        expect(descriptor.enumerable).toBe(true);
        expect(descriptor.configurable).toBe(false);
      }
    }
  });

  it("exposes readonly code and message accessors", () => {
    for (const key of ["code", "message"]) {
      const descriptor = ownDescriptor(MediaError.prototype, key);
      expect(typeof descriptor.get).toBe("function");
      expect(descriptor.set).toBeUndefined();
      expect(descriptor.enumerable).toBe(true);
    }
    const error = createMediaError(3, "corrupt");
    expect(error).toBeInstanceOf(MediaError);
    expect(error.code).toBe(3);
    expect(error.message).toBe("corrupt");
    expect(createMediaError(1).message).toBe("");
    expect(Object.prototype.toString.call(error)).toBe("[object MediaError]");
  });

  it("rejects non-integer codes and foreign receivers", () => {
    expect(() => createMediaError(1.5)).toThrow(TypeError);
    expect(() => createMediaError(NaN)).toThrow(TypeError);
    expect(() => constructIllegally(MediaError)).toThrow(TypeError);
    expect(() => getterOf(MediaError.prototype, "code")({})).toThrow(TypeError);
  });
});

describe("TimeRanges", () => {
  it("exposes length, start and end as enumerable WebIDL members", () => {
    expect(typeof ownDescriptor(TimeRanges.prototype, "length").get).toBe("function");
    for (const key of ["start", "end"]) {
      const descriptor = ownDescriptor(TimeRanges.prototype, key);
      expect(typeof descriptor.value).toBe("function");
      expect(descriptor.enumerable).toBe(true);
      expect(Reflect.get(TimeRanges.prototype, key)).toHaveLength(1);
    }
    expect(Object.prototype.toString.call(createTimeRanges([]))).toBe("[object TimeRanges]");
  });

  it("reads populated ranges and rejects out-of-range indexes", () => {
    const ranges = createTimeRanges([
      [0, 10],
      [20, 30.5],
    ] as const);
    expect(ranges.length).toBe(2);
    expect(ranges.start(0)).toBe(0);
    expect(ranges.end(0)).toBe(10);
    expect(ranges.start(1)).toBe(20);
    expect(ranges.end(1)).toBe(30.5);
    expect(domExceptionName(() => ranges.start(2))).toBe("IndexSizeError");
    expect(domExceptionName(() => ranges.end(2))).toBe("IndexSizeError");
    // -1 coerces to the unsigned long 4294967295.
    expect(domExceptionName(() => ranges.start(-1))).toBe("IndexSizeError");
  });

  it("rejects construction, missing arguments and foreign receivers", () => {
    const ranges = createTimeRanges([]);
    expect(() => constructIllegally(TimeRanges)).toThrow(TypeError);
    expect(() => callWithoutArguments(TimeRanges.prototype.start, ranges)).toThrow(TypeError);
    expect(() => getterOf(TimeRanges.prototype, "length")({})).toThrow(TypeError);
  });
});

describe("AudioTrack and AudioTrackList", () => {
  function audioList(): AudioTrackList {
    return makeElement(HTMLAudioElement, "audio").audioTracks;
  }

  it("exposes the track attributes", () => {
    for (const key of ["id", "kind", "label", "language"]) {
      const descriptor = ownDescriptor(AudioTrack.prototype, key);
      expect(typeof descriptor.get).toBe("function");
      expect(descriptor.set).toBeUndefined();
      expect(descriptor.enumerable).toBe(true);
    }
    const enabled = ownDescriptor(AudioTrack.prototype, "enabled");
    expect(typeof enabled.get).toBe("function");
    expect(typeof enabled.set).toBe("function");
    expect(enabled.enumerable).toBe(true);

    const track = createAudioTrack({ id: "a", kind: "main", label: "Main", language: "en" });
    expect(track.id).toBe("a");
    expect(track.kind).toBe("main");
    expect(track.label).toBe("Main");
    expect(track.language).toBe("en");
    expect(track.enabled).toBe(false);
    expect(createAudioTrack().id).toBe("");
    expect(Object.prototype.toString.call(track)).toBe("[object AudioTrack]");
  });

  it("exposes the list members and handlers", () => {
    expect(typeof ownDescriptor(AudioTrackList.prototype, "length").get).toBe("function");
    const getTrackById = ownDescriptor(AudioTrackList.prototype, "getTrackById");
    expect(typeof getTrackById.value).toBe("function");
    expect(getTrackById.enumerable).toBe(true);
    expect(Reflect.get(AudioTrackList.prototype, "getTrackById")).toHaveLength(1);
    for (const key of ["onchange", "onaddtrack", "onremovetrack"]) {
      const descriptor = ownDescriptor(AudioTrackList.prototype, key);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
      expect(descriptor.enumerable).toBe(true);
    }
    expect(Object.prototype.toString.call(audioList())).toBe("[object AudioTrackList]");
  });

  it("adds tracks, indexes them and fires addtrack and change", () => {
    const list = audioList();
    const added: unknown[] = [];
    list.addEventListener("addtrack", (event: Idl.Event) => {
      added.push(Reflect.get(event, "track"));
    });
    const changes: string[] = [];
    list.onchange = () => changes.push("change");

    const track = createAudioTrack({ id: "first" });
    list._addTrack(track);

    expect(list.length).toBe(1);
    expect(Reflect.get(list, 0)).toBe(track);
    expect([...list]).toEqual([track]);
    expect(list.getTrackById("first")).toBe(track);
    expect(list.getTrackById("missing")).toBeNull();
    expect(list.getTrackById(undefined)).toBeNull();
    expect(added).toEqual([track]);
    expect(changes).toEqual(["change"]);

    list._removeTrack(track);
    expect(list.length).toBe(0);
    expect([...list]).toEqual([]);
    expect(changes).toEqual(["change", "change"]);
  });

  it("fires change when a track is enabled or disabled", () => {
    const list = audioList();
    const track = createAudioTrack({ id: "a" });
    list._addTrack(track);
    const handlerChanges: string[] = [];
    const listenerChanges: string[] = [];
    const handler = (): void => {
      handlerChanges.push("change");
    };
    list.onchange = handler;
    list.addEventListener("change", () => listenerChanges.push("change"));
    expect(list.onchange).toBe(handler);

    track.enabled = true;
    expect(track.enabled).toBe(true);
    expect(handlerChanges).toHaveLength(1);
    expect(listenerChanges).toHaveLength(1);

    // Setting the same value again is a no-op.
    track.enabled = true;
    expect(handlerChanges).toHaveLength(1);
    track.enabled = false;
    expect(track.enabled).toBe(false);
    expect(handlerChanges).toHaveLength(2);
  });

  it("accepts getters and methods called on the indexed proxy", () => {
    const list = audioList();
    const track = createAudioTrack({ id: "a" });
    list._addTrack(track);
    expect(getterOf(AudioTrackList.prototype, "length")(list)).toBe(1);
    expect(Reflect.apply(AudioTrackList.prototype.getTrackById, list, ["a"])).toBe(track);
  });

  it("rejects construction, foreign receivers, missing arguments and indexed writes", () => {
    const list = audioList();
    expect(() => constructIllegally(AudioTrackList)).toThrow(TypeError);
    expect(() => constructIllegally(AudioTrack)).toThrow(TypeError);
    expect(() => getterOf(AudioTrackList.prototype, "length")({})).toThrow(TypeError);
    expect(() => callWithoutArguments(list.getTrackById, list)).toThrow(TypeError);
    expect(() => Object.assign(list, { 0: null })).toThrow(TypeError);
  });
});

describe("VideoTrack and VideoTrackList", () => {
  function videoList(): VideoTrackList {
    return makeElement(HTMLVideoElement, "video").videoTracks;
  }

  it("exposes the track attributes and selected flag", () => {
    for (const key of ["id", "kind", "label", "language"]) {
      const descriptor = ownDescriptor(VideoTrack.prototype, key);
      expect(typeof descriptor.get).toBe("function");
      expect(descriptor.set).toBeUndefined();
      expect(descriptor.enumerable).toBe(true);
    }
    const selected = ownDescriptor(VideoTrack.prototype, "selected");
    expect(typeof selected.get).toBe("function");
    expect(typeof selected.set).toBe("function");
    expect(selected.enumerable).toBe(true);

    const track = createVideoTrack({ id: "v", kind: "main", label: "Cam", language: "en" });
    expect(track.id).toBe("v");
    expect(track.kind).toBe("main");
    expect(track.label).toBe("Cam");
    expect(track.language).toBe("en");
    expect(track.selected).toBe(false);
    expect(Object.prototype.toString.call(track)).toBe("[object VideoTrack]");
  });

  it("exposes the list members including selectedIndex", () => {
    expect(typeof ownDescriptor(VideoTrackList.prototype, "length").get).toBe("function");
    expect(typeof ownDescriptor(VideoTrackList.prototype, "selectedIndex").get).toBe("function");
    expect(Reflect.get(VideoTrackList.prototype, "getTrackById")).toHaveLength(1);
    for (const key of ["onchange", "onaddtrack", "onremovetrack"]) {
      const descriptor = ownDescriptor(VideoTrackList.prototype, key);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
      expect(descriptor.enumerable).toBe(true);
    }
    expect(Object.prototype.toString.call(videoList())).toBe("[object VideoTrackList]");
  });

  it("keeps at most one track selected and fires one change per selection", () => {
    const list = videoList();
    const first = createVideoTrack({ id: "first" });
    const second = createVideoTrack({ id: "second" });
    list._addTrack(first);
    list._addTrack(second);
    expect(list.length).toBe(2);
    expect(Reflect.get(list, 1)).toBe(second);
    expect(list.getTrackById("second")).toBe(second);
    expect(list.selectedIndex).toBe(-1);

    const changes: string[] = [];
    list.onchange = () => changes.push("change");

    second.selected = true;
    expect(second.selected).toBe(true);
    expect(list.selectedIndex).toBe(1);
    expect(changes).toHaveLength(1);

    first.selected = true;
    expect(first.selected).toBe(true);
    expect(second.selected).toBe(false);
    expect(list.selectedIndex).toBe(0);
    expect(changes).toHaveLength(2);

    // Selecting the already-selected track changes nothing.
    first.selected = true;
    expect(changes).toHaveLength(2);

    first.selected = false;
    expect(first.selected).toBe(false);
    expect(list.selectedIndex).toBe(-1);
    expect(changes).toHaveLength(3);
  });

  it("accepts getters and methods called on the indexed proxy", () => {
    const list = videoList();
    const track = createVideoTrack({ id: "v" });
    list._addTrack(track);
    track.selected = true;
    expect(getterOf(VideoTrackList.prototype, "length")(list)).toBe(1);
    expect(getterOf(VideoTrackList.prototype, "selectedIndex")(list)).toBe(0);
    expect(Reflect.apply(VideoTrackList.prototype.getTrackById, list, ["v"])).toBe(track);
  });

  it("rejects construction, foreign receivers, missing arguments and indexed writes", () => {
    const list = videoList();
    expect(() => constructIllegally(VideoTrackList)).toThrow(TypeError);
    expect(() => constructIllegally(VideoTrack)).toThrow(TypeError);
    expect(() => getterOf(VideoTrackList.prototype, "selectedIndex")({})).toThrow(TypeError);
    expect(() => callWithoutArguments(list.getTrackById, list)).toThrow(TypeError);
    expect(() => Object.assign(list, { 0: null })).toThrow(TypeError);
  });
});

describe("MEDIA_IDL_INTERFACES", () => {
  it("lists the interfaces this module registers", () => {
    expect(MEDIA_IDL_INTERFACES).toEqual({
      MediaError,
      TimeRanges,
      AudioTrack,
      AudioTrackList,
      VideoTrack,
      VideoTrackList,
    });
  });
});

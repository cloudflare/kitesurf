// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// TextTrack, TextTrackList, TextTrackCue/VTTCue and HTMLTrackElement behavior.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";

const BLANK_PAGE =
  "data:text/html;charset=utf-8," + encodeURIComponent("<!doctype html><html><body></body></html>");

async function open(page: Page): Promise<void> {
  await page.goto(BLANK_PAGE, { waitUntil: "domcontentloaded", timeout: 30000 });
}

test("VTTCue and TextTrackCue expose the WebVTT cue surface", async ({ page }) => {
  await open(page);

  const result = await page.evaluate(() => {
    const thrownName = (fn: () => unknown): string => {
      try {
        fn();
        return "none";
      } catch (error) {
        if (error instanceof TypeError) return "TypeError";
        if (error instanceof DOMException) return error.name;
        return "other";
      }
    };

    const cue = new VTTCue(1, 2, "hello");
    const html = cue.getCueAsHTML();
    const initial = {
      separate: (TextTrackCue as unknown) !== (VTTCue as unknown),
      id: cue.id,
      startTime: cue.startTime,
      endTime: cue.endTime,
      pauseOnExit: cue.pauseOnExit,
      text: cue.text,
      track: cue.track,
      vertical: cue.vertical,
      snapToLines: cue.snapToLines,
      line: cue.line,
      lineAlign: cue.lineAlign,
      position: cue.position,
      positionAlign: cue.positionAlign,
      size: cue.size,
      align: cue.align,
      region: cue.region,
      onenter: cue.onenter,
      onexit: cue.onexit,
      htmlNodeType: html.nodeType,
      htmlText: html.textContent,
    };

    const failures = {
      nanStart: thrownName(() => new VTTCue(NaN, 1, "")),
      infEnd: thrownName(() => new VTTCue(0, Infinity, "")),
      baseConstructor: thrownName(() => Reflect.construct(TextTrackCue, [0, 0, ""])),
      badVertical: thrownName(() => Reflect.set(cue, "vertical", "up")),
      badAlign: thrownName(() => Reflect.set(cue, "align", "middle")),
      badLineAlign: thrownName(() => Reflect.set(cue, "lineAlign", "middle")),
      badPositionAlign: thrownName(() => Reflect.set(cue, "positionAlign", "middle")),
      bigSize: thrownName(() => Reflect.set(cue, "size", 101)),
      negativeSize: thrownName(() => Reflect.set(cue, "size", -1)),
      nanStartTime: thrownName(() => Reflect.set(cue, "startTime", NaN)),
      infStartTime: thrownName(() => Reflect.set(cue, "startTime", Infinity)),
      negInfEndTime: thrownName(() => Reflect.set(cue, "endTime", -Infinity)),
      nanEndTime: thrownName(() => Reflect.set(cue, "endTime", NaN)),
    };

    Reflect.set(cue, "vertical", "rl");
    Reflect.set(cue, "align", "left");
    Reflect.set(cue, "lineAlign", "center");
    Reflect.set(cue, "positionAlign", "line-right");
    Reflect.set(cue, "size", 50);
    Reflect.set(cue, "position", 25);
    Reflect.set(cue, "line", 3);
    Reflect.set(cue, "snapToLines", false);
    Reflect.set(cue, "id", null);
    Reflect.set(cue, "pauseOnExit", "foo");
    Reflect.set(cue, "endTime", Infinity);
    const accepted = {
      vertical: cue.vertical,
      align: cue.align,
      lineAlign: cue.lineAlign,
      positionAlign: cue.positionAlign,
      size: cue.size,
      position: cue.position,
      line: cue.line,
      snapToLines: cue.snapToLines,
      id: cue.id,
      pauseOnExit: cue.pauseOnExit,
      endTimeIsInfinity: cue.endTime === Infinity,
    };

    let entered = false;
    let exited = false;
    cue.onenter = () => {
      entered = true;
    };
    cue.onexit = () => {
      exited = true;
    };
    cue.dispatchEvent(new Event("enter"));
    cue.dispatchEvent(new Event("exit"));
    cue.onenter = null;
    cue.onexit = null;
    let enteredAfterNull = false;
    let exitedAfterNull = false;
    cue.onenter = () => {
      enteredAfterNull = true;
    };
    cue.onexit = () => {
      exitedAfterNull = true;
    };
    cue.onenter = null;
    cue.onexit = null;
    cue.dispatchEvent(new Event("enter"));
    cue.dispatchEvent(new Event("exit"));

    return {
      initial,
      failures,
      accepted,
      handlers: { entered, exited, enteredAfterNull, exitedAfterNull },
    };
  });

  expect(result.initial).toEqual({
    separate: true,
    id: "",
    startTime: 1,
    endTime: 2,
    pauseOnExit: false,
    text: "hello",
    track: null,
    vertical: "",
    snapToLines: true,
    line: "auto",
    lineAlign: "start",
    position: "auto",
    positionAlign: "auto",
    size: 100,
    align: "center",
    region: null,
    onenter: null,
    onexit: null,
    htmlNodeType: 11,
    htmlText: "hello",
  });
  expect(result.failures).toEqual({
    nanStart: "TypeError",
    infEnd: "none",
    baseConstructor: "TypeError",
    badVertical: "TypeError",
    badAlign: "TypeError",
    badLineAlign: "TypeError",
    badPositionAlign: "TypeError",
    bigSize: "IndexSizeError",
    negativeSize: "IndexSizeError",
    nanStartTime: "TypeError",
    infStartTime: "TypeError",
    negInfEndTime: "TypeError",
    nanEndTime: "TypeError",
  });
  expect(result.accepted).toEqual({
    vertical: "rl",
    align: "left",
    lineAlign: "center",
    positionAlign: "line-right",
    size: 50,
    position: 25,
    line: 3,
    snapToLines: false,
    id: "null",
    pauseOnExit: true,
    endTimeIsInfinity: true,
  });
  expect(result.handlers).toEqual({
    entered: true,
    exited: true,
    enteredAfterNull: false,
    exitedAfterNull: false,
  });
});

test("TextTrackCueList stays live, sorted and read-only by index", async ({ page }) => {
  await open(page);

  const result = await page.evaluate(() => {
    const strictIndexedAssignmentThrows = (list: object): boolean => {
      "use strict";
      try {
        (list as Record<string, unknown>)[0] = "x";
        return false;
      } catch (error) {
        return error instanceof TypeError;
      }
    };

    const video = document.createElement("video");
    document.body.appendChild(video);
    const track = video.addTextTrack("subtitles");
    track.mode = "showing";
    const list = track.cues;
    if (list === null) throw new Error("track.cues should not be null when not disabled");

    const first = new VTTCue(0, 2, "first");
    first.id = "a";
    const second = new VTTCue(0, 1, "second");
    second.id = "b";
    const third = new VTTCue(1, 2, "third");
    third.id = "c";
    track.addCue(first);
    track.addCue(second);
    track.addCue(third);

    const cueAt = (index: number): TextTrackCue => {
      const cue = list[index];
      if (cue === undefined) throw new Error(`missing cue at ${index}`);
      return cue;
    };
    const cueById = (id: unknown): TextTrackCue | null => {
      const value: unknown = Reflect.apply(list.getCueById, list, [id]);
      if (value === null) return null;
      if (!(value instanceof TextTrackCue)) throw new Error("unexpected getCueById result");
      return value;
    };

    const order = [cueAt(0).id, cueAt(1).id, cueAt(2).id];
    const iterated = Array.from(list).map((cue) => cue.id);
    const byId = list.getCueById("b") === second;
    const byObject = cueById({ toString: () => "a" }) === first;
    const emptyId = cueById("") === null;
    const nullId = cueById(null) === null;
    const undefinedId = cueById(undefined) === null;
    const outOfRange = Reflect.get(list, 3) === undefined;
    const negative = Reflect.get(list, -1) === undefined;

    const before = cueAt(0);
    const sloppySet = Reflect.set(list, "0", "x");
    const unchanged = list[0] === before;
    const strictThrows = strictIndexedAssignmentThrows(list);

    // Cue order is recomputed from the live start/end times.
    first.startTime = 0.5;
    const reordered = [cueAt(0).id, cueAt(1).id, cueAt(2).id];

    return {
      order,
      iterated,
      byId,
      byObject,
      emptyId,
      nullId,
      undefinedId,
      outOfRange,
      negative,
      sloppySet,
      unchanged,
      strictThrows,
      reordered,
      length: list.length,
    };
  });

  expect(result).toEqual({
    order: ["a", "b", "c"],
    iterated: ["a", "b", "c"],
    byId: true,
    byObject: true,
    emptyId: true,
    nullId: true,
    undefinedId: true,
    outOfRange: true,
    negative: true,
    sloppySet: false,
    unchanged: true,
    strictThrows: true,
    reordered: ["b", "a", "c"],
    length: 3,
  });
});

test("TextTrack mode, cues, active cues and cue ownership", async ({ page }) => {
  await open(page);

  const result = await page.evaluate(() => {
    const video = document.createElement("video");
    document.body.appendChild(video);
    const track = video.addTextTrack("captions", "English", "en");
    const cues = track.cues;
    const active = track.activeCues;
    if (cues === null || active === null) throw new Error("hidden track should expose cue lists");

    const initial = {
      kind: track.kind,
      label: track.label,
      language: track.language,
      id: track.id,
      inBandMetadataTrackDispatchType: track.inBandMetadataTrackDispatchType,
      mode: track.mode,
      cuesSame: track.cues === cues,
      activeSame: track.activeCues === active,
      cuesInstance: cues instanceof TextTrackCueList,
      activeInstance: active instanceof TextTrackCueList,
    };

    for (const value of [1, "", null, undefined, "DISABLED", "disabled "]) {
      Reflect.set(track, "mode", value);
    }
    const modeAfterInvalid = track.mode;
    Reflect.set(track, "mode", "showing");
    const showingCuesSame = track.cues === cues;
    Reflect.set(track, "mode", "disabled");
    const disabledCuesNull = track.cues === null;
    const disabledActiveNull = track.activeCues === null;
    Reflect.set(track, "mode", "hidden");
    const hiddenCuesSame = track.cues === cues;

    const other = video.addTextTrack("subtitles");
    const cue = new VTTCue(0, 1, "cue");
    track.addCue(cue);
    const attached = cue.track === track && track.cues?.length === 1;
    // A cue that already belongs to another track is moved out of it.
    let crossTrackAdd = "none";
    try {
      other.addCue(cue);
    } catch (error) {
      crossTrackAdd = error instanceof DOMException ? error.name : "other";
    }
    const movedOnAdd = cue.track === other && track.cues?.length === 0 && other.cues?.length === 1;
    other.removeCue(cue);
    const detachedAfterRemove = cue.track === null && other.cues?.length === 0;
    track.addCue(cue);
    const moved = cue.track === track && track.cues?.length === 1;
    let wrongTrackRemoval = "none";
    try {
      other.removeCue(cue);
    } catch (error) {
      wrongTrackRemoval = error instanceof DOMException ? error.name : "other";
    }
    const stillOnTrack = cue.track === track && track.cues?.length === 1;
    track.removeCue(cue);
    const detached = cue.track === null && track.cues?.length === 0;

    const addNonCue = (() => {
      try {
        Reflect.apply(track.addCue, track, [{}]);
        return "accepted";
      } catch (error) {
        return error instanceof TypeError ? "TypeError" : "other";
      }
    })();
    const removeNonCue = (() => {
      try {
        Reflect.apply(track.removeCue, track, [{}]);
        return "accepted";
      } catch (error) {
        return error instanceof TypeError ? "TypeError" : "other";
      }
    })();

    const activeTrack = video.addTextTrack("subtitles");
    const activeFirst = new VTTCue(0, 1, "a");
    const activeSecond = new VTTCue(1, 2, "b");
    activeTrack.addCue(activeFirst);
    activeTrack.addCue(activeSecond);
    const beforePlayback = activeTrack.activeCues?.length;
    // Active cues are maintained by the time marches on steps, which only run
    // once playback clears the show poster flag.
    void video.play();
    const activeText = activeTrack.activeCues
      ? Array.from(activeTrack.activeCues).map((activeCue) => {
          if (!(activeCue instanceof VTTCue)) throw new Error("active cue is not a VTTCue");
          return activeCue.text;
        })
      : null;

    let changed = false;
    track.oncuechange = () => {
      changed = true;
    };
    track.dispatchEvent(new Event("cuechange"));
    track.oncuechange = null;
    let changedAfterNull = false;
    track.oncuechange = () => {
      changedAfterNull = true;
    };
    track.oncuechange = null;
    track.dispatchEvent(new Event("cuechange"));

    return {
      initial,
      modeAfterInvalid,
      showingCuesSame,
      disabledCuesNull,
      disabledActiveNull,
      hiddenCuesSame,
      attached,
      crossTrackAdd,
      movedOnAdd,
      detachedAfterRemove,
      moved,
      wrongTrackRemoval,
      stillOnTrack,
      detached,
      addNonCue,
      removeNonCue,
      beforePlayback,
      activeText,
      changed,
      changedAfterNull,
    };
  });

  expect(result).toEqual({
    initial: {
      kind: "captions",
      label: "English",
      language: "en",
      id: "",
      inBandMetadataTrackDispatchType: "",
      mode: "hidden",
      cuesSame: true,
      activeSame: true,
      cuesInstance: true,
      activeInstance: true,
    },
    modeAfterInvalid: "hidden",
    showingCuesSame: true,
    disabledCuesNull: true,
    disabledActiveNull: true,
    hiddenCuesSame: true,
    attached: true,
    crossTrackAdd: "none",
    movedOnAdd: true,
    detachedAfterRemove: true,
    moved: true,
    wrongTrackRemoval: "NotFoundError",
    stillOnTrack: true,
    detached: true,
    addNonCue: "TypeError",
    removeNonCue: "TypeError",
    beforePlayback: 0,
    activeText: ["a"],
    changed: true,
    changedAfterNull: false,
  });
});

test("TextTrackList is [SameObject], ordered, live and eventful", async ({ page }) => {
  await open(page);

  const result = await page.evaluate(() => {
    const strictIndexedAssignmentThrows = (list: object): boolean => {
      "use strict";
      try {
        (list as Record<string, unknown>)[0] = "x";
        return false;
      } catch (error) {
        return error instanceof TypeError;
      }
    };

    const video = document.createElement("video");
    document.body.appendChild(video);
    const list = video.textTracks;
    const sameObject = video.textTracks === list;
    const emptyLength = list.length;
    video.addTextTrack("subtitles", "b");
    const trackEl = document.createElement("track");
    trackEl.id = "child";
    trackEl.label = "a";
    video.appendChild(trackEl);
    video.addTextTrack("subtitles", "c");

    const trackAt = (index: number): TextTrack => {
      const track = list[index];
      if (track === undefined) throw new Error(`missing track at ${index}`);
      return track;
    };

    const labels = [trackAt(0).label, trackAt(1).label, trackAt(2).label];
    const length = list.length;
    const byId = list.getTrackById("child") === trackEl.track;
    const missing = list.getTrackById("missing") === null;
    const iterated = Array.from(list).map((track) => track.label);

    const addTrackState: { type: string; track: TextTrack | null; isTrackEvent: boolean } = {
      type: "",
      track: null,
      isTrackEvent: false,
    };
    list.onaddtrack = (event) => {
      addTrackState.type = event.type;
      addTrackState.track = event.track;
      addTrackState.isTrackEvent = event instanceof TrackEvent;
    };
    const dispatched = video.addTextTrack("metadata", "meta");
    const addTrackMatches = addTrackState.track === dispatched;
    const addTrackEvent = {
      type: addTrackState.type,
      isTrackEvent: addTrackState.isTrackEvent,
    };
    list.onaddtrack = null;

    let changed = false;
    list.onchange = () => {
      changed = true;
    };
    list.dispatchEvent(new Event("change"));
    list.onchange = null;

    let removed = false;
    list.onremovetrack = () => {
      removed = true;
    };
    list.dispatchEvent(new Event("removetrack"));
    list.onremovetrack = null;

    const before = list[0];
    const sloppySet = Reflect.set(list, "0", "x");
    const unchanged = list[0] === before;
    const strictThrows = strictIndexedAssignmentThrows(list);

    return {
      sameObject,
      emptyLength,
      labels,
      length,
      byId,
      missing,
      iterated,
      addTrackEvent,
      addTrackMatches,
      changed,
      removed,
      sloppySet,
      unchanged,
      strictThrows,
    };
  });

  expect(result).toEqual({
    sameObject: true,
    emptyLength: 0,
    labels: ["a", "b", "c"],
    length: 3,
    byId: true,
    missing: true,
    iterated: ["a", "b", "c"],
    addTrackEvent: { type: "addtrack", isTrackEvent: true },
    addTrackMatches: true,
    changed: true,
    removed: true,
    sloppySet: false,
    unchanged: true,
    strictThrows: true,
  });
});

test("negative control: track and cue classes are not constructible from page code", async ({
  page,
}) => {
  await open(page);

  const result = await page.evaluate(() => {
    const construct = (ctor: Function): string => {
      try {
        Reflect.construct(ctor, []);
        return "accepted";
      } catch (error) {
        return error instanceof TypeError ? "TypeError" : "other";
      }
    };
    const video = document.createElement("video");
    const track = video.addTextTrack("subtitles");
    return {
      textTrack: construct(TextTrack),
      textTrackList: construct(TextTrackList),
      textTrackCueList: construct(TextTrackCueList),
      textTrackCue: construct(TextTrackCue),
      cueListStillWorks: track.cues !== null && track.cues.length === 0,
      listStillWorks: video.textTracks.length === 1,
      unknownTrackNotAdded: (() => {
        const before = video.textTracks.length;
        try {
          Reflect.apply(video.addTextTrack, video, ["bogus"]);
        } catch {
          return video.textTracks.length === before;
        }
        return false;
      })(),
    };
  });

  expect(result).toEqual({
    textTrack: "TypeError",
    textTrackList: "TypeError",
    textTrackCueList: "TypeError",
    textTrackCue: "TypeError",
    cueListStillWorks: true,
    listStillWorks: true,
    unknownTrackNotAdded: true,
  });
});

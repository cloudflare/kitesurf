// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// GamepadEvent is a constructible Event subclass. Its gamepad attribute reflects the init
// dictionary, and its timestamp shares performance.now()'s clock and time origin.
// https://w3c.github.io/gamepad/#gamepadevent-interface

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const EMPTY = "<!doctype html><html><body></body></html>";

test("GamepadEvent constructs as an Event with a null gamepad", async ({ page }) => {
  await setContent(page, EMPTY);

  const result = (await page.evaluate(() => {
    const before = performance.now();
    // The IDL marks the init dictionary optional even though lib.dom types it as required.
    // @ts-expect-error one-argument construction is valid WebIDL
    const event = new GamepadEvent("test");
    const after = performance.now();

    return {
      isEvent: event instanceof Event,
      type: event.type,
      gamepadIsNull: event.gamepad === null,
      timeStampInRange: event.timeStamp >= before && event.timeStamp <= after,
    };
  })) as {
    isEvent: boolean;
    type: string;
    gamepadIsNull: boolean;
    timeStampInRange: boolean;
  };

  expect(result).toEqual({
    isEvent: true,
    type: "test",
    gamepadIsNull: true,
    timeStampInRange: true,
  });
});

test("GamepadEvent keeps the gamepad object from its init dictionary", async ({ page }) => {
  await setContent(page, EMPTY);

  const result = (await page.evaluate(() => {
    const gamepad = { id: "fake-pad", index: 0, connected: true };
    const event = new GamepadEvent("gamepadconnected", { gamepad } as GamepadEventInit);
    // @ts-expect-error one-argument construction is valid WebIDL
    const other = new GamepadEvent("gamepadconnected");

    return {
      type: event.type,
      sameGamepad: event.gamepad === gamepad,
      otherIsNull: other.gamepad === null,
    };
  })) as {
    type: string;
    sameGamepad: boolean;
    otherIsNull: boolean;
  };

  expect(result).toEqual({
    type: "gamepadconnected",
    sameGamepad: true,
    otherIsNull: true,
  });
});

// Negative control: the gamepad attribute belongs to GamepadEvent, not every Event.
test("a plain Event exposes no gamepad attribute", async ({ page }) => {
  await setContent(page, EMPTY);

  const result = (await page.evaluate(() => {
    const event = new Event("test");
    return {
      hasGamepad: "gamepad" in event,
      value: (event as Event & { gamepad?: unknown }).gamepad,
    };
  })) as { hasGamepad: boolean; value: unknown };

  expect(result).toEqual({ hasGamepad: false, value: undefined });
});

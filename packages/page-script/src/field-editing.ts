// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Moves the caret and selects text in an <input> or <textarea>, for the mouse and the keyboard.
// Layout knows the lines, so it says where each click and key goes.

import type { KeyEventInit } from "@kitesurf/jsrpc-types/page-script";
import { geometryDom } from "./paint.ts";
import { ksGlobal, state } from "./state.ts";
import type { ShimElement } from "./types.ts";

type ClickUnit = "character" | "word" | "paragraph";
type DeletionUnit = "character" | "word" | "lineboundary";
type StepUnit = ClickUnit | DeletionUnit | "line" | "page" | "documentboundary";
type StepWay = "backward" | "forward" | "left" | "right";

const DELETIONS = {
  character: "deleteContent",
  word: "deleteWord",
  lineboundary: "deleteSoftLine",
} as const;

export type DeletionInputType = `${(typeof DELETIONS)[DeletionUnit]}${"Backward" | "Forward"}`;

export interface FieldStep {
  unit: StepUnit;
  way: StepWay;
}

export interface FieldDeletion extends FieldStep {
  unit: DeletionUnit;
  way: "backward" | "forward";
  inputType: DeletionInputType;
}

type FieldCommand =
  | { kind: "all" }
  | { kind: "move"; step: FieldStep }
  | { kind: "delete"; deletion: FieldDeletion };

const NON_TEXT_INPUT_TYPES = new Set([
  "button",
  "checkbox",
  "color",
  "file",
  "hidden",
  "image",
  "radio",
  "range",
  "reset",
  "submit",
]);

export function isTextField(element: ShimElement | null | undefined): element is ShimElement {
  if (!element || (element.tagName !== "INPUT" && element.tagName !== "TEXTAREA")) return false;
  if (element.tagName === "INPUT" && NON_TEXT_INPUT_TYPES.has(String(element.type || ""))) {
    return false;
  }
  return !element.hasAttribute?.("disabled");
}

function deletion(unit: DeletionUnit, way: "backward" | "forward"): FieldCommand {
  const inputType = `${DELETIONS[unit]}${way === "forward" ? "Forward" : "Backward"}` as const;
  return { kind: "delete", deletion: { unit, way, inputType } };
}

function move(unit: StepUnit, way: StepWay): FieldCommand {
  return { kind: "move", step: { unit, way } };
}

// What a key does in a text field, or null for a key that is none of its business. A Mac goes by
// words with Option and to the ends with Command, and sites tell their users so by user agent.
export function fieldCommand(init: KeyEventInit): FieldCommand | null {
  const { key, altKey, ctrlKey, metaKey } = init;
  const isMac = /\bMacintosh\b/.test(String(ksGlobal.navigator?.userAgent ?? ""));
  const isOption = isMac && !!altKey;
  const isCommand = isMac && !!metaKey;
  const unit = isCommand ? "lineboundary" : ctrlKey || isOption ? "word" : "character";
  if (key === "Backspace") return deletion(unit, "backward");
  if (key === "Delete") return deletion(unit, "forward");
  if (key === "a" || key === "A") {
    return isCommand || (ctrlKey && !altKey) ? { kind: "all" } : null;
  }
  // Elsewhere these go back in the history or belong to the window manager.
  // They must not move the caret on the way.
  if ((altKey && !isOption) || (metaKey && !isCommand)) return null;
  const isUp = key === "ArrowUp" || key === "PageUp";
  const vertical = isUp ? "backward" : "forward";
  switch (key) {
    case "ArrowLeft":
      return move(unit, "left");
    case "ArrowRight":
      return move(unit, "right");
    case "ArrowUp":
    case "ArrowDown":
      if (ctrlKey) return null;
      return move(isCommand ? "documentboundary" : isOption ? "paragraph" : "line", vertical);
    case "PageUp":
    case "PageDown":
      return ctrlKey || isOption || isCommand ? null : move("page", vertical);
    case "Home":
      return move(ctrlKey ? "documentboundary" : "lineboundary", "backward");
    case "End":
      return move(ctrlKey ? "documentboundary" : "lineboundary", "forward");
    default:
      return null;
  }
}

// The end of the selection that stays when the user extends it, and the caret.
// Both are the same offset if nothing is selected.
export function fieldSelection(field: ShimElement): [number, number] {
  return field.__ksSelectionEnds?.() ?? [0, 0];
}

export function selectInField(field: ShimElement, anchor: number, caret: number): void {
  field.__ksSelect?.(anchor, caret);
}

export function revealCaret(field: ShimElement): void {
  if (field._id !== undefined) state.dom?.revealCaret(field._id);
}

export function steppedCaret(
  field: ShimElement,
  { unit, way }: FieldStep,
  extend: boolean,
): number | undefined {
  if (field._id === undefined) return undefined;
  return geometryDom()?.movedFieldCaret(field._id, unit, way, extend);
}

export function moveInField(field: ShimElement, step: FieldStep, extend: boolean): void {
  const caret = steppedCaret(field, step, extend);
  if (caret === undefined) return;
  selectInField(field, extend ? fieldSelection(field)[0] : caret, caret);
  revealCaret(field);
}

// What the press selected that a drag goes on from. The drag never gives that up, so it can go
// back over a double-clicked word and to the other side of it.
export interface FieldDrag {
  field: ShimElement;
  unit: ClickUnit;
  start: number;
  end: number;
}

function clickedRange(
  field: ShimElement,
  unit: ClickUnit,
  x: number,
  y: number,
): [number, number] | null {
  if (field._id === undefined) return null;
  const range = geometryDom()?.fieldRangeAt(field._id, x, y, unit);
  return range ? [range[0], range[1]] : null;
}

function selectFromPress(press: FieldDrag, [start, end]: [number, number]): void {
  if (start < press.start) selectInField(press.field, press.end, start);
  else selectInField(press.field, press.start, Math.max(end, press.end));
}

export function pressInField(
  field: ShimElement,
  event: { detail?: number; shiftKey?: boolean },
  x: number,
  y: number,
): FieldDrag | null {
  const clicks = event.shiftKey ? 1 : (event.detail ?? 1);
  const unit = clicks > 2 ? "paragraph" : clicks === 2 ? "word" : "character";
  const range = clickedRange(field, unit, x, y);
  if (!range) return null;
  const [start, end] = range;
  const [anchor] = fieldSelection(field);
  const press: FieldDrag = event.shiftKey
    ? { field, unit, start: anchor, end: anchor }
    : { field, unit, start, end };
  selectFromPress(press, range);
  return press;
}

// The pointer may be outside the field, which scrolls after it. A paragraph can end far away from
// the pointer, and the field must not jump there.
export function dragInField(press: FieldDrag, x: number, y: number): void {
  const range = clickedRange(press.field, press.unit, x, y);
  if (!range) return;
  selectFromPress(press, range);
  if (press.unit !== "paragraph") revealCaret(press.field);
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Moves the caret and selects text in an <input> or <textarea>, for the mouse and the keyboard.
// Layout knows the lines, so it says where each click and key goes.

import type { KeyEventInit } from "@kitesurf/jsrpc-types/page-script";
import { geometryDom } from "./paint.ts";
import { state } from "./state.ts";
import type { ShimElement } from "./types.ts";

type ClickUnit = "character" | "word" | "paragraph";
type DeletionUnit = "character" | "word" | "lineboundary";
type StepUnit = ClickUnit | DeletionUnit | "line" | "page" | "documentboundary";
type DeletionWay = "backward" | "forward";
type StepWay = DeletionWay | "left" | "right";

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
  way: DeletionWay;
}

type FieldCommand =
  | { kind: "all" }
  | { kind: "move"; step: FieldStep; extend: boolean }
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

export function deletionInputType(unit: DeletionUnit, way: DeletionWay): DeletionInputType {
  return `${DELETIONS[unit]}${way === "forward" ? "Forward" : "Backward"}`;
}

const COMMAND_UNITS: Record<string, StepUnit> = {
  up: "line",
  down: "line",
  word: "word",
  page: "page",
  line: "lineboundary",
  paragraph: "paragraph",
  document: "documentboundary",
};

const COMMAND_WAYS: Record<string, StepWay> = {
  left: "left",
  right: "right",
  up: "backward",
  backward: "backward",
  beginning: "backward",
};

const EDITING_COMMAND =
  /^(move|delete)(word|page|to)?(left|right|up|down|backward|forward|beginning|end)(?:end)?(?:of(line|paragraph|document))?(andmodifyselection)?$/;

function isDeletionUnit(unit: StepUnit): unit is DeletionUnit {
  return Object.hasOwn(DELETIONS, unit);
}

// An editing command by its name, such as "moveWordLeft" or "deleteToBeginningOfLine". A client
// on a Mac sends them, as only it knows which keys mean what there.
function namedCommand(name: string): FieldCommand | null {
  const command = name.toLowerCase();
  if (command === "selectall") return { kind: "all" };
  const [, verb, kind, side, end, extend] = EDITING_COMMAND.exec(command) ?? [];
  if (!verb) return null;
  const unit = COMMAND_UNITS[end ?? kind ?? side] ?? "character";
  const way = COMMAND_WAYS[side] ?? "forward";
  if (verb === "move") return { kind: "move", step: { unit, way }, extend: !!extend };
  if (!isDeletionUnit(unit) || way === "left" || way === "right") return null;
  return { kind: "delete", deletion: { unit, way } };
}

// What a key does in a text field, or null for a key that is none of its business. Which keys
// these are goes by the machine that the browser runs on, not by the one it claims to be.
function keyCommand(init: KeyEventInit): FieldCommand | null {
  const { key, altKey, ctrlKey, metaKey } = init;
  const unit = ctrlKey ? "word" : "character";
  if (key === "Backspace") return { kind: "delete", deletion: { unit, way: "backward" } };
  if (key === "Delete") return { kind: "delete", deletion: { unit, way: "forward" } };
  if (key === "a" || key === "A") return ctrlKey && !altKey ? { kind: "all" } : null;
  // These go back in the history or belong to the window manager.
  // They must not move the caret on the way.
  if (altKey || metaKey) return null;
  const move = (by: StepUnit, way: StepWay): FieldCommand => ({
    kind: "move",
    step: { unit: by, way },
    extend: !!init.shiftKey,
  });
  switch (key) {
    case "ArrowLeft":
      return move(unit, "left");
    case "ArrowRight":
      return move(unit, "right");
    case "ArrowUp":
      return ctrlKey ? null : move("line", "backward");
    case "ArrowDown":
      return ctrlKey ? null : move("line", "forward");
    case "PageUp":
      return ctrlKey ? null : move("page", "backward");
    case "PageDown":
      return ctrlKey ? null : move("page", "forward");
    case "Home":
      return move(ctrlKey ? "documentboundary" : "lineboundary", "backward");
    case "End":
      return move(ctrlKey ? "documentboundary" : "lineboundary", "forward");
    default:
      return null;
  }
}

// Commands that come with a key take the place of what the key does itself. If none is about the
// text, such as one that scrolls the page, the key does what it always does.
export function fieldCommands(init: KeyEventInit): FieldCommand[] {
  const named = (init.commands ?? []).map(namedCommand);
  const commands = named.some((command) => command !== null) ? named : [keyCommand(init)];
  return commands.filter((command) => command !== null);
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

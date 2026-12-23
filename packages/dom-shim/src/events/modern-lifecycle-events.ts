// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the command invoker, page lifecycle, and device event surfaces the pinned IDL
// requires: <button command/commandfor> reflection and activation, PageTransitionEvent and
// BeforeUnloadEvent construction, and DeviceMotion/DeviceOrientation init coercion.

import type * as Idl from "../idl/types.generated.js";
import { ELEMENT_NODE, HTML_NS, MAX_SHADOW_ROOT_HOPS } from "../constants.js";
import { asciiLowercase } from "../util/strings.js";
import { Element } from "../element/element.js";
import {
  clearExplicitElement,
  getExplicitElement,
  setExplicitElement,
} from "../element/explicit-elements.js";
import { elementWithIdInTree } from "../element/html-tag.js";
import { HTMLElement } from "../element/html-element.js";
import {
  closeDialogFromCommand,
  isDialogModal,
  openDialogFromCommand,
  requestCloseDialog,
} from "../element/dialog.js";
import { dispatchTrustedEvent } from "./dispatch.js";
import {
  KsBeforeUnloadEvent,
  KsDeviceMotionEvent,
  KsDeviceOrientationEvent,
  KsEvent,
  KsPageTransitionEvent,
} from "./event.js";
import { KsCommandEvent } from "./web-events.js";

const BUILTIN_DIALOG_COMMANDS: ReadonlySet<string> = new Set([
  "show-modal",
  "close",
  "request-close",
]);
const BUILTIN_POPOVER_COMMANDS: ReadonlySet<string> = new Set([
  "toggle-popover",
  "show-popover",
  "hide-popover",
]);
const ALL_BUILTIN_COMMANDS: ReadonlySet<string> = new Set([
  ...BUILTIN_DIALOG_COMMANDS,
  ...BUILTIN_POPOVER_COMMANDS,
]);
// A popover attribute is valid only with one of these values; anything else is not a popover.
const POPOVER_ATTRIBUTE_VALUES: ReadonlySet<string> = new Set(["", "auto", "manual", "hint"]);
const EMPTY_INIT: object = Object.freeze({});

export const DEVICE_EVENT_HANDLERS = [
  "ondevicemotion",
  "ondeviceorientation",
  "ondeviceorientationabsolute",
] as const;

/** The subset of EventTarget the device handler installer needs. */
export type CompatEventListener = (event: object) => void;

export interface EventTargetLike {
  addEventListener(type: string, listener: CompatEventListener, options?: unknown): void;
  removeEventListener(type: string, listener: CompatEventListener, options?: unknown): void;
}

export interface CommandInvokerHooks {
  readonly CommandEvent?: typeof KsCommandEvent;
  readonly openDialogFromCommand?: (
    dialog: Element,
    modal: boolean,
    source: Element | null,
  ) => void;
  readonly closeDialogFromCommand?: (
    dialog: Element,
    returnValue: string | undefined,
    source: Element | null,
  ) => void;
  readonly requestCloseDialog?: (
    dialog: Element,
    returnValue: string | undefined,
    source: Element | null,
  ) => void;
  readonly showPopover?: (target: Element, source: Element | null) => void;
  readonly hidePopover?: (target: Element, source: Element | null) => void;
  readonly togglePopover?: (target: Element, source: Element | null) => void;
}

export interface ModernLifecycleInstallTargets {
  readonly ButtonPrototype?: object;
  readonly PageTransitionEvent?: typeof KsPageTransitionEvent;
  readonly BeforeUnloadEvent?: typeof KsBeforeUnloadEvent;
  readonly DeviceMotionEvent?: typeof KsDeviceMotionEvent;
  readonly DeviceOrientationEvent?: typeof KsDeviceOrientationEvent;
  readonly windowTarget?: EventTargetLike;
  readonly isSecureContext?: boolean;
  readonly commandHooks?: CommandInvokerHooks;
  readonly globalTarget?: Record<string, unknown>;
}

export interface ModernLifecycleInstallResult {
  readonly PageTransitionEvent: typeof KsPageTransitionEvent;
  readonly BeforeUnloadEvent: typeof KsBeforeUnloadEvent;
  readonly DeviceMotionEvent: typeof KsDeviceMotionEvent;
  readonly DeviceOrientationEvent: typeof KsDeviceOrientationEvent;
  readonly commandCompatInstalled: boolean;
  readonly deviceHandlersInstalled: boolean;
}

export interface LifecycleEventInit extends Idl.EventInit {
  readonly persisted?: boolean;
}

// The command attribute is a valid custom command only with the two-dash prefix, and a valid
// built-in command only in its ASCII-lowercase form.
// https://html.spec.whatwg.org/multipage/form-elements.html#dom-button-command
export function normalizeCommandValue(raw: string | null): string {
  if (raw === null) return "";
  if (raw.startsWith("--")) return raw;
  const lower = asciiLowercase(raw);
  return ALL_BUILTIN_COMMANDS.has(lower) ? lower : "";
}

// --- Button command invokers ------------------------------------------------

interface CommandForElementReceiver {
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
  getRootNode(options?: { composed?: boolean }): unknown;
}

interface RootCarrier {
  getRootNode(options?: { composed?: boolean }): unknown;
}

function rootCarrier(value: unknown): RootCarrier | null {
  if (value === null || typeof value !== "object") return null;
  return typeof Reflect.get(value, "getRootNode") === "function" ? (value as RootCarrier) : null;
}

function rootNodeOf(node: RootCarrier): object | null {
  try {
    const root: unknown = node.getRootNode();
    return root !== null && typeof root === "object" ? root : null;
  } catch {
    return null;
  }
}

// The shadow-including tree order test that decides whether an explicitly set invokee is
// reachable from the invoker's tree. A shadow root hides its light-DOM descendants' targets.
// https://dom.spec.whatwg.org/#concept-shadow-including-inclusive-ancestor
function isShadowIncludingAncestorOf(candidateRoot: object, nodeRoot: object): boolean {
  let current: object | null = nodeRoot;
  for (let hops = 0; current !== null && hops < MAX_SHADOW_ROOT_HOPS; hops++) {
    if (current === candidateRoot) return true;
    const host = rootCarrier(Reflect.get(current, "host"));
    if (host === null) return false;
    current = rootNodeOf(host);
  }
  return false;
}

function elementReferenceOf(value: unknown): Element | null {
  if (value instanceof Element) return value;
  if (value === null || typeof value !== "object") return null;
  if (Reflect.get(value, "nodeType") !== ELEMENT_NODE) return null;
  return value as Element;
}

function commandForElementGetter(this: CommandForElementReceiver): Element | null {
  const explicit = getExplicitElement(this, "commandfor");
  if (explicit !== undefined) {
    if (this.getAttribute("commandfor") !== "") {
      // A non-empty attribute means a page write replaced the stored reference.
      clearExplicitElement(this, "commandfor");
    } else {
      const explicitRoot = rootNodeOf(explicit);
      const ownRoot = rootNodeOf(this);
      return explicitRoot !== null &&
        ownRoot !== null &&
        isShadowIncludingAncestorOf(explicitRoot, ownRoot)
        ? explicit
        : null;
    }
  }
  const ref = this.getAttribute("commandfor");
  if (ref === null || ref === "") return null;
  const found = elementWithIdInTree(this, ref);
  return found !== null && found.nodeType === ELEMENT_NODE ? found : null;
}

function commandForElementSetter(this: CommandForElementReceiver, value: unknown): void {
  if (value === null || value === undefined) {
    clearExplicitElement(this, "commandfor");
    this.removeAttribute("commandfor");
    return;
  }
  const target = elementReferenceOf(value);
  if (target === null) {
    throw new TypeError(
      "Failed to set the 'commandForElement' property on 'HTMLButtonElement': " +
        "Failed to convert value to 'Element'.",
    );
  }
  // The attribute is written first so an attribute-mutation hook cannot drop the reference.
  this.setAttribute("commandfor", "");
  setExplicitElement(this, "commandfor", target);
}

const installedButtonPrototypes = new WeakSet<object>();
let installedCommandHooks: CommandInvokerHooks | undefined;

/** Installs the commandfor reflection the pinned IDL requires on an HTMLButtonElement prototype. */
export function installButtonCommandCompat(buttonProto: object, hooks?: CommandInvokerHooks): void {
  installedCommandHooks = hooks;
  if (installedButtonPrototypes.has(buttonProto)) return;
  installedButtonPrototypes.add(buttonProto);
  Object.defineProperty(buttonProto, "commandForElement", {
    configurable: true,
    enumerable: true,
    get: commandForElementGetter,
    set: commandForElementSetter,
  });
}

function isCommandButton(el: Element): boolean {
  return el.localName === "button" && el.namespaceURI === HTML_NS;
}

function resolveCommandTarget(button: Element): Element | null {
  let candidate: unknown;
  try {
    candidate = Reflect.get(button, "commandForElement");
  } catch {
    return null;
  }
  return elementReferenceOf(candidate);
}

function isPopoverCommandTarget(target: Element): boolean {
  const value = target.getAttribute("popover");
  return value !== null && POPOVER_ATTRIBUTE_VALUES.has(asciiLowercase(value));
}

function commandAppliesTo(command: string, target: Element): boolean {
  if (command.startsWith("--")) return true;
  if (BUILTIN_DIALOG_COMMANDS.has(command)) return target.localName === "dialog";
  if (BUILTIN_POPOVER_COMMANDS.has(command)) return isPopoverCommandTarget(target);
  return false;
}

// A form-associated button only invokes commands with an explicit type=button; the implicit
// submit type and an invalid type both keep the command inactive.
// https://html.spec.whatwg.org/multipage/form-elements.html#attr-button-type
function isCommandInactiveFormButton(button: Element, rawType: string): boolean {
  if (rawType === "submit" || rawType === "reset") return true;
  let form: unknown;
  try {
    form = Reflect.get(button, "form");
  } catch {
    return true;
  }
  return form !== null && form !== undefined && rawType !== "button";
}

function commandReturnValue(button: Element): string | undefined {
  return button.hasAttribute("value") ? (button.getAttribute("value") ?? "") : undefined;
}

function runPopoverCommand(
  target: Element,
  source: Element | null,
  action: "show" | "hide" | "toggle",
): void {
  if (!(target instanceof HTMLElement)) return;
  if (!target.isConnected || isDialogModal(target)) return;
  const options: Idl.TogglePopoverOptions = source instanceof HTMLElement ? { source } : {};
  try {
    if (action === "show") target.showPopover(options);
    else if (action === "hide") target.hidePopover();
    else target.togglePopover(options);
  } catch {
    // A command's default action reports no exception to the click that ran it.
  }
}

function runCommandDefaultAction(
  command: string,
  target: Element,
  button: Element,
  hooks: CommandInvokerHooks,
): void {
  if (command === "show-modal") {
    (hooks.openDialogFromCommand ?? openDialogFromCommand)(target, true, button);
    return;
  }
  if (command === "close") {
    const value = commandReturnValue(button);
    (hooks.closeDialogFromCommand ?? closeDialogFromCommand)(target, value, button);
    return;
  }
  if (command === "request-close") {
    const value = commandReturnValue(button);
    (hooks.requestCloseDialog ?? requestCloseDialog)(target, value, button);
    return;
  }
  if (command === "show-popover") (hooks.showPopover ?? defaultShowPopover)(target, button);
  else if (command === "hide-popover") (hooks.hidePopover ?? defaultHidePopover)(target, button);
  else if (command === "toggle-popover") {
    (hooks.togglePopover ?? defaultTogglePopover)(target, button);
  }
}

function defaultShowPopover(target: Element, source: Element | null): void {
  runPopoverCommand(target, source, "show");
}

function defaultHidePopover(target: Element, source: Element | null): void {
  runPopoverCommand(target, source, "hide");
}

function defaultTogglePopover(target: Element, source: Element | null): void {
  runPopoverCommand(target, source, "toggle");
}

/**
 * Runs a button's command invocation: snapshots the command, dispatches a trusted CommandEvent,
 * then applies the built-in default action. https://html.spec.whatwg.org/#attr-button-commandfor
 */
export function invokeButtonCommand(button: Element, hooks?: CommandInvokerHooks): boolean {
  const active = hooks ?? installedCommandHooks ?? {};
  if (!isCommandButton(button)) return false;
  if (Reflect.get(button, "disabled") === true) return false;
  const rawType = asciiLowercase(button.getAttribute("type") ?? "");
  if (isCommandInactiveFormButton(button, rawType)) return false;
  const target = resolveCommandTarget(button);
  if (target === null) return false;
  // The command is snapshotted before dispatch: a listener that rewrites the attribute does not
  // change the invocation in flight.
  const command = normalizeCommandValue(button.getAttribute("command"));
  if (command === "") return false;
  if (!commandAppliesTo(command, target)) return false;
  const CommandEventCtor = active.CommandEvent ?? KsCommandEvent;
  const event = new CommandEventCtor("command", {
    bubbles: false,
    cancelable: true,
    composed: true,
    source: button,
    command,
  });
  dispatchTrustedEvent(target, event);
  if (event.defaultPrevented) return true;
  runCommandDefaultAction(command, target, button, active);
  return true;
}

// --- Page lifecycle events --------------------------------------------------

function assertArguments(iface: string, present: number): void {
  if (present >= 1) return;
  throw new TypeError(
    `Failed to construct '${iface}': 1 argument required, but only ${present} present.`,
  );
}

// WebIDL dictionary conversion: a primitive is not a dictionary and throws.
function assertDictionaryInit(init: unknown, iface: string): object {
  if (init === undefined || init === null) return EMPTY_INIT;
  if (typeof init !== "object") {
    throw new TypeError(
      `Failed to construct '${iface}': The provided value is not of type '${iface}Init'.`,
    );
  }
  return init;
}

function eventInitFrom(dict: object): { bubbles: boolean; cancelable: boolean; composed: boolean } {
  return {
    bubbles: Boolean(Reflect.get(dict, "bubbles")),
    cancelable: Boolean(Reflect.get(dict, "cancelable")),
    composed: Boolean(Reflect.get(dict, "composed")),
  };
}

const brandedPersistedPrototypes = new WeakSet<object>();

// The persisted getter is brand-checked so a foreign receiver throws instead of reading state.
function installPersistedBrandCheck(BaseCtor: typeof KsPageTransitionEvent): void {
  const proto = BaseCtor.prototype;
  if (brandedPersistedPrototypes.has(proto)) return;
  brandedPersistedPrototypes.add(proto);
  const descriptor = Object.getOwnPropertyDescriptor(proto, "persisted");
  const original = descriptor?.get;
  if (typeof original !== "function") return;
  Object.defineProperty(proto, "persisted", {
    configurable: true,
    enumerable: true,
    get(this: unknown): boolean {
      if (!(this instanceof BaseCtor)) throw new TypeError("Illegal invocation");
      return Boolean(Reflect.apply(original, this, []));
    },
    set: undefined,
  });
}

/** Wraps a PageTransitionEvent constructor with the WebIDL argument and init checks. */
export function createCompatPageTransitionEvent(
  BaseCtor: typeof KsPageTransitionEvent = KsPageTransitionEvent,
): typeof KsPageTransitionEvent {
  installPersistedBrandCheck(BaseCtor);
  return new Proxy(BaseCtor, {
    construct(target, args, newTarget): object {
      assertArguments("PageTransitionEvent", args.length);
      const dict = assertDictionaryInit(args[1], "PageTransitionEvent");
      const init = {
        ...eventInitFrom(dict),
        persisted: Boolean(Reflect.get(dict, "persisted")),
      };
      return Reflect.construct(target, [String(args[0]), init], newTarget);
    },
  });
}

export const BEFORE_UNLOAD_TOKEN: unique symbol = Symbol("kitesurfBeforeUnload");

/** Creates the UA's beforeunload event; BeforeUnloadEvent has no page-visible constructor. */
export function createBeforeUnloadEvent(
  type = "beforeunload",
  init?: Idl.EventInit,
): KsBeforeUnloadEvent {
  return new KsBeforeUnloadEvent(type, init);
}

/**
 * Wraps a BeforeUnloadEvent constructor so only the UA token constructs it, matching the pinned
 * IDL's `constructible: false`. Instances still satisfy `instanceof BeforeUnloadEvent`.
 */
export function createCompatBeforeUnloadEvent(
  BaseCtor: typeof KsBeforeUnloadEvent = KsBeforeUnloadEvent,
): typeof KsBeforeUnloadEvent {
  const Compat = new Proxy(BaseCtor, {
    construct(target, args, newTarget): object {
      if (args[0] !== BEFORE_UNLOAD_TOKEN) throw new TypeError("Illegal constructor");
      const type = args.length >= 2 ? String(args[1]) : "beforeunload";
      const init = args.length >= 3 ? args[2] : undefined;
      return Reflect.construct(target, [type, init], newTarget);
    },
  });
  // The pinned IDL gives BeforeUnloadEvent length 0, and finalizeInterface keeps it configurable.
  if (Compat.length !== 0) {
    Object.defineProperty(Compat, "length", {
      value: 0,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
  return Compat;
}

/** Builds the event a lifecycle dispatch needs, with the interface each event type requires. */
export function createLifecycleEvent(
  type: string,
  init?: LifecycleEventInit,
): KsEvent | KsBeforeUnloadEvent {
  if (type === "pageshow" || type === "pagehide") {
    return new KsPageTransitionEvent(type, {
      bubbles: Boolean(init?.bubbles),
      cancelable: Boolean(init?.cancelable),
      persisted: Boolean(init?.persisted),
    });
  }
  if (type === "beforeunload") {
    // BeforeUnloadEvent's string returnValue deliberately overrides Event's boolean one, so the
    // union return type keeps the concrete class instead of asserting it away.
    return createBeforeUnloadEvent("beforeunload", {
      bubbles: Boolean(init?.bubbles),
      cancelable: init?.cancelable ?? true,
    });
  }
  return new KsEvent(type, init);
}

// --- Device motion and orientation events -----------------------------------

// WebIDL `double?`: null and undefined are null, everything else goes through Number(), and a
// non-finite result throws. A throwing valueOf propagates unchanged.
function toNullableDouble(value: unknown, member: string): number | null {
  if (value === undefined || value === null) return null;
  const n = Number(value);
  if (!Number.isFinite(n)) throw new TypeError(`${member} is not a finite double.`);
  return n === 0 ? 0 : n;
}

// WebIDL `double`: a missing member takes the default, null becomes 0, and non-finite throws.
function toFiniteDouble(value: unknown, member: string, defaultValue: number): number {
  if (value === undefined) return defaultValue;
  const n = Number(value);
  if (!Number.isFinite(n)) throw new TypeError(`${member} is not a finite double.`);
  return n === 0 ? 0 : n;
}

interface NestedDictionaryMembers {
  readonly name: string;
  readonly members: readonly string[];
}

const ACCELERATION_MEMBERS: NestedDictionaryMembers = {
  name: "acceleration",
  members: ["x", "y", "z"],
};
const ACCELERATION_INCLUDING_GRAVITY_MEMBERS: NestedDictionaryMembers = {
  name: "accelerationIncludingGravity",
  members: ["x", "y", "z"],
};
const ROTATION_RATE_MEMBERS: NestedDictionaryMembers = {
  name: "rotationRate",
  members: ["alpha", "beta", "gamma"],
};

function nestedDictionary(
  dict: object,
  spec: NestedDictionaryMembers,
  iface: string,
): Record<string, number | null> | undefined {
  const raw: unknown = Reflect.get(dict, spec.name);
  if (raw === undefined) return undefined;
  if (raw !== null && typeof raw !== "object" && typeof raw !== "function") {
    throw new TypeError(
      `Failed to construct '${iface}': member ${spec.name} is not of type dictionary.`,
    );
  }
  // WebIDL turns a null dictionary value into an empty dictionary, so its members are null.
  const source: object = raw === null ? EMPTY_INIT : raw;
  const out: Record<string, number | null> = {};
  for (const member of spec.members) {
    out[member] = toNullableDouble(Reflect.get(source, member), member);
  }
  return out;
}

/** Wraps a DeviceMotionEvent constructor with the WebIDL dictionary coercion. */
export function createCompatDeviceMotionEvent(
  BaseCtor: typeof KsDeviceMotionEvent = KsDeviceMotionEvent,
): typeof KsDeviceMotionEvent {
  return new Proxy(BaseCtor, {
    construct(target, args, newTarget): object {
      assertArguments("DeviceMotionEvent", args.length);
      const dict = assertDictionaryInit(args[1], "DeviceMotionEvent");
      const init: Record<string, unknown> = { ...eventInitFrom(dict) };
      const acceleration = nestedDictionary(dict, ACCELERATION_MEMBERS, "DeviceMotionEvent");
      if (acceleration !== undefined) init.acceleration = acceleration;
      const includingGravity = nestedDictionary(
        dict,
        ACCELERATION_INCLUDING_GRAVITY_MEMBERS,
        "DeviceMotionEvent",
      );
      if (includingGravity !== undefined) init.accelerationIncludingGravity = includingGravity;
      const rotationRate = nestedDictionary(dict, ROTATION_RATE_MEMBERS, "DeviceMotionEvent");
      if (rotationRate !== undefined) init.rotationRate = rotationRate;
      init.interval = toFiniteDouble(Reflect.get(dict, "interval"), "interval", 0);
      return Reflect.construct(target, [String(args[0]), init], newTarget);
    },
  });
}

/** Wraps a DeviceOrientationEvent constructor with the WebIDL dictionary coercion. */
export function createCompatDeviceOrientationEvent(
  BaseCtor: typeof KsDeviceOrientationEvent = KsDeviceOrientationEvent,
): typeof KsDeviceOrientationEvent {
  return new Proxy(BaseCtor, {
    construct(target, args, newTarget): object {
      assertArguments("DeviceOrientationEvent", args.length);
      const dict = assertDictionaryInit(args[1], "DeviceOrientationEvent");
      const init = {
        ...eventInitFrom(dict),
        alpha: toNullableDouble(Reflect.get(dict, "alpha"), "alpha"),
        beta: toNullableDouble(Reflect.get(dict, "beta"), "beta"),
        gamma: toNullableDouble(Reflect.get(dict, "gamma"), "gamma"),
        absolute: Boolean(Reflect.get(dict, "absolute")),
      };
      return Reflect.construct(target, [String(args[0]), init], newTarget);
    },
  });
}

const installedDeviceHandlerTargets = new WeakSet<object>();

/**
 * Installs ondevicemotion, ondeviceorientation and ondeviceorientationabsolute on a window.
 * They are secure-context only and behave like the other Window event handler properties.
 */
export function installDeviceEventHandlers(
  target: EventTargetLike,
  options?: { isSecureContext?: boolean },
): void {
  if (options?.isSecureContext === false) return;
  const owner: object = target;
  if (installedDeviceHandlerTargets.has(owner)) return;
  installedDeviceHandlerTargets.add(owner);
  const handlers = new Map<string, Function>();
  const wrappers = new Map<string, CompatEventListener>();
  for (const name of DEVICE_EVENT_HANDLERS) {
    const eventType = name.slice(2);
    Object.defineProperty(owner, name, {
      configurable: true,
      enumerable: true,
      get(this: unknown): Function | null {
        return handlers.get(name) ?? null;
      },
      set(this: unknown, value: unknown): void {
        const previous = wrappers.get(name);
        if (previous !== undefined) {
          target.removeEventListener(eventType, previous, false);
          wrappers.delete(name);
        }
        if (typeof value !== "function") {
          handlers.delete(name);
          return;
        }
        handlers.set(name, value);
        const wrapper: CompatEventListener = (event: object): void => {
          const current = handlers.get(name);
          if (current !== undefined) Reflect.apply(current, owner, [event]);
        };
        wrappers.set(name, wrapper);
        target.addEventListener(eventType, wrapper, false);
      },
    });
  }
}

// --- Central installer ------------------------------------------------------

function defineGlobalCompat(target: Record<string, unknown>, name: string, value: unknown): void {
  const current = Object.getOwnPropertyDescriptor(target, name);
  if (current !== undefined && !current.configurable) return;
  Object.defineProperty(target, name, {
    value,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}

/** Installs every compat surface this module owns; safe to call more than once. */
export function installModernLifecycleEvents(
  targets: ModernLifecycleInstallTargets = {},
): ModernLifecycleInstallResult {
  if (targets.ButtonPrototype !== undefined) {
    installButtonCommandCompat(targets.ButtonPrototype, targets.commandHooks);
  }
  const pageTransition =
    targets.PageTransitionEvent === undefined
      ? KsPageTransitionEvent
      : createCompatPageTransitionEvent(targets.PageTransitionEvent);
  const beforeUnload =
    targets.BeforeUnloadEvent === undefined
      ? KsBeforeUnloadEvent
      : createCompatBeforeUnloadEvent(targets.BeforeUnloadEvent);
  const deviceMotion =
    targets.DeviceMotionEvent === undefined
      ? KsDeviceMotionEvent
      : createCompatDeviceMotionEvent(targets.DeviceMotionEvent);
  const deviceOrientation =
    targets.DeviceOrientationEvent === undefined
      ? KsDeviceOrientationEvent
      : createCompatDeviceOrientationEvent(targets.DeviceOrientationEvent);
  const globalTarget = targets.globalTarget;
  if (globalTarget !== undefined) {
    if (targets.PageTransitionEvent !== undefined) {
      defineGlobalCompat(globalTarget, "PageTransitionEvent", pageTransition);
    }
    if (targets.BeforeUnloadEvent !== undefined) {
      defineGlobalCompat(globalTarget, "BeforeUnloadEvent", beforeUnload);
    }
    if (targets.DeviceMotionEvent !== undefined) {
      defineGlobalCompat(globalTarget, "DeviceMotionEvent", deviceMotion);
    }
    if (targets.DeviceOrientationEvent !== undefined) {
      defineGlobalCompat(globalTarget, "DeviceOrientationEvent", deviceOrientation);
    }
  }
  const deviceHandlersInstalled =
    targets.windowTarget !== undefined && targets.isSecureContext !== false;
  if (targets.windowTarget !== undefined) {
    installDeviceEventHandlers(targets.windowTarget, { isSecureContext: targets.isSecureContext });
  }
  return {
    PageTransitionEvent: pageTransition,
    BeforeUnloadEvent: beforeUnload,
    DeviceMotionEvent: deviceMotion,
    DeviceOrientationEvent: deviceOrientation,
    commandCompatInstalled: targets.ButtonPrototype !== undefined,
    deviceHandlersInstalled,
  };
}

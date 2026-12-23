// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Assembles element and form classes in dependency order and installs shared element behavior.

import { DOMRectReadOnly, DOMRect, DOMRectList } from "./rect.js";
import "./reflect.js";
import { installIdlHandlersOn } from "./event-handlers.js";
import {
  runCloneSteps,
  runCloneStepsDeep,
  inputStateOf,
  inputTypeOf,
  inputValueMode,
  uncheckSiblingRadios,
} from "./forms/input-state.js";
import {
  resolveFormOwner,
  isFormListed,
  isDisabledInFormContext,
  formListedDescendants,
} from "./forms/listed.js";
import { selectOptions, resyncSelectLabel } from "./forms/select-options.js";
import { supportsSelection, selectionStateOf, installSelectionMixin } from "./forms/selection.js";
import {
  isValidEmail,
  isValidUrl,
  computeValidity,
  willValidate,
  makeValidityState,
  ValidityStateImpl,
  installValidityMixin,
} from "./forms/validity.js";
import { isLabelable, labelsForControl } from "./forms/labelable.js";
import { setFormDataEventConstructor } from "./forms/submission.js";
import { notifyImageResults, notifyStylesheetResults, onImageInserted } from "./load-events.js";
import {
  Element,
  parseFragmentInContext,
  registerElementClickHook,
  setFocusContextHooks,
} from "./element.js";
import "./dialog.js";
import {
  getTopModalDialog,
  onDialogLightDismissClick,
  onNodeDisconnectedForDialog,
  pruneDisconnectedDialogs,
  setToggleEventConstructor,
} from "./dialog.js";
import {
  invokePopoverTarget,
  onNodeDisconnectedForPopover,
  popoverLightDismissOnClick,
  pruneDisconnectedPopovers,
} from "./popover.js";
import { activateSummaryIfNeeded, onDetailsInserted } from "./details.js";
import { markSelectPresent, onSelectTreeMutation } from "./forms/select-options.js";
import {
  HTMLElement,
  HTMLSelectedContentElement,
  wrapHtmlElementConstructor,
  defineHTMLClass,
  InternalElementCtorToken,
} from "./html-element.js";
import { HTMLInputElement } from "./forms/input.js";
import { HTMLTextAreaElement } from "./forms/textarea.js";
import { HTMLSelectElement, HTMLOptionElement, HTMLOptGroupElement } from "./forms/select.js";
import { HTMLButtonElement } from "./forms/button.js";
import { HTMLLabelElement } from "./forms/label.js";
import { HTMLFieldSetElement, HTMLLegendElement } from "./forms/fieldset.js";
import { HTMLOutputElement } from "./forms/output.js";
import { HTMLFormElement } from "./forms/form.js";
import { HTMLProgressElement, HTMLMeterElement } from "./forms/meter.js";
import {
  HTMLDataListElement,
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLPictureElement,
  HTMLSourceElement,
  HTMLDivElement,
  HTMLSpanElement,
  HTMLParagraphElement,
  HTMLHeadingElement,
  HTMLBodyElement,
  HTMLHtmlElement,
  HTMLHeadElement,
  HTMLTitleElement,
  HTMLScriptElement,
  HTMLLinkElement,
  HTMLMetaElement,
  HTMLStyleElement,
  HTMLBaseElement,
  HTMLBRElement,
  HTMLHRElement,
  HTMLPreElement,
  HTMLQuoteElement,
  HTMLUListElement,
  HTMLOListElement,
  HTMLLIElement,
  HTMLDListElement,
  HTMLMenuElement,
  HTMLTableCaptionElement,
  HTMLTableColElement,
  HTMLTemplateElement,
  HTMLTimeElement,
  HTMLDetailsElement,
  HTMLDialogElement,
  HTMLModElement,
  HTMLDataElement,
  HTMLMapElement,
  HTMLTrackElement,
  HTMLParamElement,
  HTMLDirectoryElement,
  HTMLFontElement,
  HTMLFrameElement,
  HTMLFrameSetElement,
  HTMLMarqueeElement,
  HTMLUnknownElement,
} from "./html-classes.js";
import { HTMLIFrameElement, HTMLEmbedElement, HTMLObjectElement } from "./embedded.js";
import {
  HTMLMediaElement,
  HTMLAudioElement,
  HTMLVideoElement,
  MEDIA_IDL_INTERFACES,
} from "./media.js";
import { SVGElement, SVG_ELEMENT_INTERFACES, resolveSvgElementClass } from "./svg.js";
import {
  SVGAngle,
  SVGAnimatedAngle,
  SVGAnimatedBoolean,
  SVGAnimatedEnumeration,
  SVGAnimatedInteger,
  SVGAnimatedLength,
  SVGAnimatedLengthList,
  SVGAnimatedNumber,
  SVGAnimatedNumberList,
  SVGAnimatedPreserveAspectRatio,
  SVGAnimatedRect,
  SVGAnimatedString,
  SVGAnimatedTransformList,
  SVGLength,
  SVGLengthList,
  SVGNumber,
  SVGNumberList,
  SVGPointList,
  SVGPreserveAspectRatio,
  SVGStringList,
  SVGTransform,
  SVGTransformList,
  SVGUnitTypes,
} from "./svg-types.js";
import { HTMLImageElement } from "./image.js";
import {
  HTMLTableElement,
  HTMLTableSectionElement,
  HTMLTableRowElement,
  HTMLTableCellElement,
} from "./table.js";
import { HTMLCanvasElement } from "./canvas.js";
import {
  applyDeclarativeShadowRoots,
  getHTMLOf,
  HTMLSlotElement,
  setHTMLUnsafeOn,
} from "./shadow.js";
import "./tag-attributes.js";
import { resolveElementClass } from "./resolve.js";
import { declaredElementNamespace } from "./html-tag.js";

// The SVG animated and value interfaces page-script publishes as globals. SVGRect, SVGPoint
// and SVGMatrix are aliases of the DOM types, not these value classes.
export const SVG_TYPES = {
  SVGNumber,
  SVGLength,
  SVGAngle,
  SVGTransform,
  SVGTransformList,
  SVGLengthList,
  SVGNumberList,
  SVGPointList,
  SVGStringList,
  SVGPreserveAspectRatio,
  SVGUnitTypes,
  SVGAnimatedBoolean,
  SVGAnimatedEnumeration,
  SVGAnimatedInteger,
  SVGAnimatedNumber,
  SVGAnimatedString,
  SVGAnimatedLength,
  SVGAnimatedAngle,
  SVGAnimatedRect,
  SVGAnimatedPreserveAspectRatio,
  SVGAnimatedLengthList,
  SVGAnimatedNumberList,
  SVGAnimatedTransformList,
} as const;

export const HTML_ELEMENT_INTERFACES = {
  HTMLInputElement,
  HTMLTextAreaElement,
  HTMLSelectElement,
  HTMLOptionElement,
  HTMLOptGroupElement,
  HTMLButtonElement,
  HTMLLabelElement,
  HTMLFieldSetElement,
  HTMLLegendElement,
  HTMLOutputElement,
  HTMLDataListElement,
  HTMLProgressElement,
  HTMLMeterElement,
  HTMLFormElement,
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLImageElement,
  HTMLPictureElement,
  HTMLSourceElement,
  HTMLDivElement,
  HTMLSpanElement,
  HTMLParagraphElement,
  HTMLHeadingElement,
  HTMLBodyElement,
  HTMLHtmlElement,
  HTMLHeadElement,
  HTMLTitleElement,
  HTMLScriptElement,
  HTMLLinkElement,
  HTMLMetaElement,
  HTMLStyleElement,
  HTMLBaseElement,
  HTMLBRElement,
  HTMLHRElement,
  HTMLPreElement,
  HTMLQuoteElement,
  HTMLUListElement,
  HTMLOListElement,
  HTMLLIElement,
  HTMLDListElement,
  HTMLMenuElement,
  HTMLTableElement,
  HTMLTableRowElement,
  HTMLTableCellElement,
  HTMLTableSectionElement,
  HTMLTableCaptionElement,
  HTMLTableColElement,
  HTMLIFrameElement,
  HTMLVideoElement,
  HTMLAudioElement,
  HTMLMediaElement,
  HTMLCanvasElement,
  HTMLEmbedElement,
  HTMLObjectElement,
  HTMLTemplateElement,
  HTMLSlotElement,
  HTMLTimeElement,
  HTMLDetailsElement,
  HTMLDialogElement,
  HTMLModElement,
  HTMLDataElement,
  HTMLMapElement,
  HTMLTrackElement,
  HTMLParamElement,
  HTMLDirectoryElement,
  HTMLFontElement,
  HTMLFrameElement,
  HTMLFrameSetElement,
  HTMLMarqueeElement,
  HTMLSelectedContentElement,
  HTMLUnknownElement,
} as const;

export {
  Element,
  HTMLElement,
  HTMLInputElement,
  HTMLTextAreaElement,
  HTMLSelectElement,
  HTMLOptionElement,
  HTMLOptGroupElement,
  HTMLButtonElement,
  HTMLLabelElement,
  HTMLFieldSetElement,
  HTMLOutputElement,
  HTMLProgressElement,
  HTMLMeterElement,
  HTMLFormElement,
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLImageElement,
  HTMLTitleElement,
  HTMLScriptElement,
  HTMLLinkElement,
  HTMLMetaElement,
  HTMLStyleElement,
  HTMLBaseElement,
  HTMLTableElement,
  HTMLTableRowElement,
  HTMLTableSectionElement,
  HTMLObjectElement,
  HTMLDetailsElement,
  HTMLDialogElement,
  resolveElementClass,
  resolveSvgElementClass,
  SVGElement,
  SVG_ELEMENT_INTERFACES,
  declaredElementNamespace,
  MEDIA_IDL_INTERFACES,
  defineHTMLClass,
  runCloneSteps,
  runCloneStepsDeep,
  inputStateOf,
  inputTypeOf,
  inputValueMode,
  uncheckSiblingRadios,
  resolveFormOwner,
  selectOptions,
  resyncSelectLabel,
  supportsSelection,
  selectionStateOf,
  installSelectionMixin,
  isValidEmail,
  isValidUrl,
  computeValidity,
  willValidate,
  makeValidityState,
  ValidityStateImpl,
  installValidityMixin,
  isLabelable,
  labelsForControl,
  isFormListed,
  isDisabledInFormContext,
  formListedDescendants,
  installIdlHandlersOn,
  InternalElementCtorToken,
  DOMRectReadOnly,
  DOMRect,
  DOMRectList,
  notifyImageResults,
  notifyStylesheetResults,
  onImageInserted,
  applyDeclarativeShadowRoots,
  getHTMLOf,
  setHTMLUnsafeOn,
  parseFragmentInContext,
  setToggleEventConstructor,
  setFormDataEventConstructor,
  markSelectPresent,
  onSelectTreeMutation,
  onDetailsInserted,
  onNodeDisconnectedForPopover,
  onNodeDisconnectedForDialog,
  pruneDisconnectedPopovers,
  pruneDisconnectedDialogs,
  registerElementClickHook,
  setFocusContextHooks,
  getTopModalDialog,
  wrapHtmlElementConstructor,
  HTMLSelectedContentElement,
};

registerElementClickHook(activateSummaryIfNeeded);
registerElementClickHook(invokePopoverTarget);
registerElementClickHook(popoverLightDismissOnClick);
registerElementClickHook(onDialogLightDismissClick);

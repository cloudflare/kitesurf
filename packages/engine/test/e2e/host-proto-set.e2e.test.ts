// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A host object in a prototype chain follows OrdinarySetWithOwnDescriptor:
// own accessor setters receive the receiver, non-writable data refuses, and
// writable or missing data defines the property on the receiver.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("Reflect.set on a host object writes to the receiver, not the host", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(`(function () {
    var host = document.body;
    var receiver = {};

    var reflectOk = Reflect.set(host, "probe", 1, receiver);

    var setterThis = null;
    var setterValue = null;
    Object.defineProperty(host, "hostAccessor", {
      configurable: true,
      set: function (value) {
        setterThis = this;
        setterValue = value;
      }
    });
    var accessorOk = Reflect.set(host, "hostAccessor", 9, receiver);
    var reflectSetterThis = setterThis;
    var reflectSetterValue = setterValue;

    Object.defineProperty(host, "hostReadonly", {
      configurable: true,
      writable: false,
      value: 4
    });
    var readonlyReceiver = {};
    var readonlyOk = Reflect.set(host, "hostReadonly", 5, readonlyReceiver);

    Object.defineProperty(host, "hostWritable", {
      configurable: true,
      writable: true,
      value: 4
    });
    var writableReceiver = {};
    var writableOk = Reflect.set(host, "hostWritable", 5, writableReceiver);

    var child = Object.create(host);
    child.assigned = 3;

    var directReceiver = Object.create(host);
    directReceiver.hostAccessor = 11;

    return {
      reflectOk: reflectOk,
      receiverOwnProbe: Object.prototype.hasOwnProperty.call(receiver, "probe"),
      receiverProbe: Object.prototype.hasOwnProperty.call(receiver, "probe") ? receiver.probe : null,
      hostOwnProbe: Object.prototype.hasOwnProperty.call(host, "probe"),
      hostProbe: Object.prototype.hasOwnProperty.call(host, "probe") ? host.probe : null,
      accessorOk: accessorOk,
      setterThisIsReceiver: reflectSetterThis === receiver,
      setterValue: reflectSetterValue,
      directSetterThisIsReceiver: setterThis === directReceiver,
      directSetterValue: setterValue,
      readonlyOk: readonlyOk,
      readonlyReceiverOwn: Object.prototype.hasOwnProperty.call(readonlyReceiver, "hostReadonly"),
      hostReadonly: host.hostReadonly,
      writableOk: writableOk,
      writableReceiverOwn: Object.prototype.hasOwnProperty.call(writableReceiver, "hostWritable"),
      writableReceiverValue: Object.prototype.hasOwnProperty.call(writableReceiver, "hostWritable") ? writableReceiver.hostWritable : null,
      hostWritable: host.hostWritable,
      childOwnAssigned: Object.prototype.hasOwnProperty.call(child, "assigned"),
      childAssigned: child.assigned,
      hostOwnAssigned: Object.prototype.hasOwnProperty.call(host, "assigned")
    };
  })()`);

  expect(result).toEqual({
    reflectOk: true,
    receiverOwnProbe: true,
    receiverProbe: 1,
    hostOwnProbe: false,
    hostProbe: null,
    accessorOk: true,
    setterThisIsReceiver: true,
    setterValue: 9,
    directSetterThisIsReceiver: true,
    directSetterValue: 11,
    readonlyOk: false,
    readonlyReceiverOwn: false,
    hostReadonly: 4,
    writableOk: true,
    writableReceiverOwn: true,
    writableReceiverValue: 5,
    hostWritable: 4,
    childOwnAssigned: true,
    childAssigned: 3,
    hostOwnAssigned: false,
  });
});

test("Reflect.set through a custom element prototype chain writes to the receiver", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(`(function () {
    class CustomElement extends HTMLElement {}
    customElements.define("host-proto-custom", CustomElement);
    var element = document.createElement("host-proto-custom");
    var receiver = {};
    var ok = Reflect.set(element, "customProbe", 7, receiver);
    return {
      ok: ok,
      receiverOwn: Object.prototype.hasOwnProperty.call(receiver, "customProbe"),
      receiverValue: Object.prototype.hasOwnProperty.call(receiver, "customProbe") ? receiver.customProbe : null,
      elementOwn: Object.prototype.hasOwnProperty.call(element, "customProbe"),
      elementValue: Object.prototype.hasOwnProperty.call(element, "customProbe") ? element.customProbe : null,
      prototypeOwn: Object.prototype.hasOwnProperty.call(HTMLElement.prototype, "customProbe"),
      chainReachesHTMLElement: Object.getPrototypeOf(CustomElement.prototype) === HTMLElement.prototype
    };
  })()`);

  expect(result).toEqual({
    ok: true,
    receiverOwn: true,
    receiverValue: 7,
    elementOwn: false,
    elementValue: null,
    prototypeOwn: false,
    chainReachesHTMLElement: true,
  });
});

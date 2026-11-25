// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Slottable mixin adds assignedSlot to Element and Text only, and a
// ProcessingInstruction is its own CharacterData interface over a text node.
// https://dom.spec.whatwg.org/#slottable

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("assignedSlot is own on Element and Text, absent from Node and Comment", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const element = document.createElement("div");
    const text = document.createTextNode("text");
    const comment = document.createComment("comment");
    const pi = document.createProcessingInstruction("target", "data");
    const elementDescriptor = Object.getOwnPropertyDescriptor(Element.prototype, "assignedSlot");
    const textDescriptor = Object.getOwnPropertyDescriptor(Text.prototype, "assignedSlot");
    return {
      elementHas: "assignedSlot" in element,
      textHas: "assignedSlot" in text,
      commentHas: "assignedSlot" in comment,
      piHas: "assignedSlot" in pi,
      nodePrototypeHas: "assignedSlot" in Node.prototype,
      elementOwnAccessor: !!elementDescriptor?.get && !elementDescriptor.set,
      textOwnAccessor: !!textDescriptor?.get && !textDescriptor.set,
      elementSlot: element.assignedSlot,
      textSlot: text.assignedSlot,
    };
  });
  expect(result).toEqual({
    elementHas: true,
    textHas: true,
    commentHas: false,
    piHas: false,
    nodePrototypeHas: false,
    elementOwnAccessor: true,
    textOwnAccessor: true,
    elementSlot: null,
    textSlot: null,
  });
});

test("ProcessingInstruction is its own CharacterData interface", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const pi = document.createProcessingInstruction("target", "data");
    const clone = pi.cloneNode(false) as ProcessingInstruction;
    let constructorThrew = false;
    try {
      new ProcessingInstruction();
    } catch (error) {
      constructorThrew = error instanceof TypeError;
    }
    pi.appendData("!");
    const appended = pi.data;
    const substring = pi.substringData(0, 2);
    pi.replaceData(0, 4, "DATA");
    return {
      isProcessingInstruction: pi instanceof ProcessingInstruction,
      isCharacterData: pi instanceof CharacterData,
      isText: pi instanceof Text,
      isNode: pi instanceof Node,
      target: pi.target,
      nodeType: pi.nodeType,
      nodeName: pi.nodeName,
      sheet: pi.sheet,
      length: pi.length,
      appended,
      substring,
      replaced: pi.data,
      ownTarget: Object.prototype.hasOwnProperty.call(pi, "target"),
      ownNodeType: Object.prototype.hasOwnProperty.call(pi, "nodeType"),
      ownNodeName: Object.prototype.hasOwnProperty.call(pi, "nodeName"),
      classString: Object.prototype.toString.call(pi),
      interfaceName: ProcessingInstruction.name,
      cloneIsProcessingInstruction: clone instanceof ProcessingInstruction,
      cloneIsText: clone instanceof Text,
      cloneTarget: clone.target,
      cloneData: clone.data,
      cloneNodeType: clone.nodeType,
      constructorThrew,
    };
  });
  expect(result).toEqual({
    isProcessingInstruction: true,
    isCharacterData: true,
    isText: false,
    isNode: true,
    target: "target",
    nodeType: 7,
    nodeName: "target",
    sheet: null,
    length: 5,
    appended: "data!",
    substring: "da",
    replaced: "DATA!",
    ownTarget: false,
    ownNodeType: false,
    ownNodeName: false,
    classString: "[object ProcessingInstruction]",
    interfaceName: "ProcessingInstruction",
    cloneIsProcessingInstruction: true,
    cloneIsText: false,
    cloneTarget: "target",
    cloneData: "data",
    cloneNodeType: 7,
    constructorThrew: true,
  });
});

test("open and closed shadow roots update Element and Text assignedSlot", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const host = document.createElement("div");
    const childElement = document.createElement("b");
    const childText = document.createTextNode("");
    host.appendChild(childElement);
    host.appendChild(childText);

    const shadowRoot = host.attachShadow({ mode: "open" });
    const slot = document.createElement("slot");
    shadowRoot.appendChild(slot);
    // Attribute changes only re-run slot assignment for a connected tree.
    document.body.appendChild(host);

    const defaultSlot = [childElement.assignedSlot === slot, childText.assignedSlot === slot];

    slot.name = "foo";
    const renamed = [childElement.assignedSlot, childText.assignedSlot];

    childElement.slot = "foo";
    const elementReassigned = childElement.assignedSlot === slot;
    const textStillUnassigned = childText.assignedSlot === null;

    slot.removeAttribute("name");
    const defaultAgain = [childElement.assignedSlot === slot, childText.assignedSlot === slot];

    const closedHost = document.createElement("div");
    const closedChild = document.createElement("b");
    const closedText = document.createTextNode("");
    closedHost.appendChild(closedChild);
    closedHost.appendChild(closedText);
    const closedRoot = closedHost.attachShadow({ mode: "closed" });
    const closedSlot = document.createElement("slot");
    closedRoot.appendChild(closedSlot);

    const detached = document.createElement("div");
    const detachedText = document.createTextNode("x");

    return {
      defaultSlot,
      renamed,
      elementReassigned,
      textStillUnassigned,
      defaultAgain,
      closed: [closedChild.assignedSlot, closedText.assignedSlot],
      closedSlot: closedSlot.assignedSlot,
      detached: [detached.assignedSlot, detachedText.assignedSlot],
    };
  });
  expect(result).toEqual({
    defaultSlot: [true, true],
    renamed: [null, null],
    elementReassigned: true,
    textStillUnassigned: true,
    defaultAgain: [false, true],
    closed: [null, null],
    closedSlot: null,
    detached: [null, null],
  });
});

test("Comment and ProcessingInstruction keep CharacterData behavior", async ({ page }) => {
  await setContent(page, "<!doctype html><body></body>");
  const result = await page.evaluate(() => {
    const comment = document.createComment("a");
    comment.appendData("b");
    comment.insertData(1, "X");

    const pi = document.createProcessingInstruction("target", "a");
    pi.appendData("b");

    const container = document.createElement("div");
    container.appendChild(document.createTextNode("hello"));
    container.appendChild(document.createComment("ignored"));
    container.appendChild(document.createProcessingInstruction("target", "ignored"));

    return {
      commentData: comment.data,
      commentLength: comment.length,
      commentSubstring: comment.substringData(0, 2),
      piData: pi.data,
      piLength: pi.length,
      piSubstring: pi.substringData(0, 2),
      textContent: container.textContent,
      commentAssignedSlot: "assignedSlot" in comment,
      piAssignedSlot: "assignedSlot" in pi,
    };
  });
  expect(result).toEqual({
    commentData: "aXb",
    commentLength: 3,
    commentSubstring: "aX",
    piData: "ab",
    piLength: 2,
    piSubstring: "ab",
    textContent: "hello",
    commentAssignedSlot: false,
    piAssignedSlot: false,
  });
});

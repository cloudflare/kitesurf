// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML "the template element" cloning steps copy template.content on a deep clone once the
// source content was materialized, and a ProcessingInstruction is not slottable.
// https://html.spec.whatwg.org/multipage/scripting.html#the-template-element
// https://dom.spec.whatwg.org/#slottable

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("deep clones copy materialized template content", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const template = document.createElement("template");
    template.innerHTML =
      '<div id="outer"><template id="inner"><span id="deep">x</span></template></div>';
    // innerHTML already materialized the content; the clone must copy it, not the empty
    // element child list.
    const clone = template.cloneNode(true) as HTMLTemplateElement;
    const cloneContent = clone.content;

    // A container clone reaches the same template through runCloneStepsDeep's recursion.
    const container = document.createElement("div");
    const wrapped = document.createElement("template");
    wrapped.innerHTML =
      '<p id="wrapped"><template id="wrappedInner"><i id="wrappedDeep"></i></template></p>';
    container.append(wrapped);
    const containerClone = container.cloneNode(true) as HTMLDivElement;
    const wrappedClone = containerClone.querySelector("template") as HTMLTemplateElement;

    // A child appended directly to the source template after its content was read is the
    // template's own child, so the clone keeps it there instead of sweeping it into content.
    const withLight = document.createElement("template");
    withLight.innerHTML = '<span id="inContent"></span>';
    const light = document.createElement("b");
    light.id = "light";
    withLight.append(light);
    const withLightClone = withLight.cloneNode(true) as HTMLTemplateElement;

    const innerClone = cloneContent.querySelector("#inner") as HTMLTemplateElement;
    const wrappedInner = wrappedClone.content.querySelector("#wrappedInner") as HTMLTemplateElement;

    return {
      cloneContentChildren: cloneContent.childNodes.length,
      cloneOuterId: cloneContent.querySelector("#outer")?.id ?? null,
      innerContentId: innerClone.content.querySelector("#deep")?.id ?? null,
      innerContentText: innerClone.content.querySelector("#deep")?.textContent ?? null,
      sourceStillHasContent: template.content.querySelector("#outer")?.id ?? null,
      independentNodes:
        innerClone.content.querySelector("#deep") !== template.content.querySelector("#deep"),
      wrappedContentId: wrappedClone.content.querySelector("#wrapped")?.id ?? null,
      wrappedInnerId: wrappedInner.content.querySelector("#wrappedDeep")?.id ?? null,
      lightChildren: withLightClone.childNodes.length,
      lightChildId: (withLightClone.firstChild as Element | null)?.id ?? null,
      lightContentIds: Array.from(withLightClone.content.childNodes).map(
        (n) => (n as Element).id ?? n.nodeName,
      ),
      sourceLightChildren: withLight.childNodes.length,
      sourceContentIds: Array.from(withLight.content.childNodes).map(
        (n) => (n as Element).id ?? n.nodeName,
      ),
    };
  });

  expect(result).toEqual({
    cloneContentChildren: 1,
    cloneOuterId: "outer",
    innerContentId: "deep",
    innerContentText: "x",
    sourceStillHasContent: "outer",
    independentNodes: true,
    wrappedContentId: "wrapped",
    wrappedInnerId: "wrappedDeep",
    lightChildren: 1,
    lightChildId: "light",
    lightContentIds: ["inContent"],
    sourceLightChildren: 1,
    sourceContentIds: ["inContent"],
  });
});

test("a shallow template clone leaves content alone", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const template = document.createElement("template");
    template.innerHTML = '<span id="inContent"></span>';
    void template.content;
    const shallow = template.cloneNode(false) as HTMLTemplateElement;
    return {
      shallowContentChildren: shallow.content.childNodes.length,
      sourceContentChildren: template.content.childNodes.length,
    };
  });

  expect(result).toEqual({ shallowContentChildren: 0, sourceContentChildren: 1 });
});

test("a deep clone of unmaterialized template content copies it once", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    // innerHTML parses the template without materializing its content. A page parse does not
    // reach here either, because the navigation shim reads every template's content.
    const holder = document.createElement("div");
    holder.innerHTML =
      '<template id="raw"><div id="rawOuter"><template id="rawInner"><span id="rawDeep">x</span></template></div></template>';
    const template = holder.querySelector("#raw") as HTMLTemplateElement;
    // Precondition: the parser's children are still the element's own, so .content is empty.
    const sourceLightChildrenBeforeClone = template.childNodes.length;

    const clone = template.cloneNode(true) as HTMLTemplateElement;
    const content = clone.content;
    const inner = content.querySelector("#rawInner") as HTMLTemplateElement | null;
    return {
      sourceLightChildrenBeforeClone,
      contentChildren: content.childNodes.length,
      outerCount: content.querySelectorAll("#rawOuter").length,
      innerContentId: inner?.content.querySelector("#rawDeep")?.id ?? null,
      innerDeepCount: inner?.content.querySelectorAll("#rawDeep").length ?? 0,
      innerContentChildren: inner?.content.childNodes.length ?? -1,
      sourceContentId: template.content.querySelector("#rawOuter")?.id ?? null,
      sourceLightChildrenAfterClone: template.childNodes.length,
    };
  });

  expect(result).toEqual({
    sourceLightChildrenBeforeClone: 1,
    contentChildren: 1,
    outerCount: 1,
    innerContentId: "rawDeep",
    innerDeepCount: 1,
    innerContentChildren: 1,
    sourceContentId: "rawOuter",
    sourceLightChildrenAfterClone: 0,
  });
});

test("importNode copies nested template content and honours selfOnly", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    // createTestTree shape: the imported content holds an element with a nested template.
    const outer = document.createElement("template");
    outer.innerHTML =
      '<div id="outerHost"><template id="inner"><span id="innerTarget">x</span></template></div>';
    const sourceInner = outer.content.querySelector("#inner") as HTMLTemplateElement;
    // Materialize the nested content: importing must copy it, not the empty child list.
    void sourceInner.content;

    const imported = document.importNode(outer.content, true);
    const importedInner = imported.querySelector("#inner") as HTMLTemplateElement | null;

    // selfOnly imports the element alone: no children and no template content.
    const host = document.createElement("div");
    host.innerHTML = '<p id="child">c</p><template id="tpl"><b id="deep">d</b></template>';
    const tpl = host.querySelector("#tpl") as HTMLTemplateElement;
    void tpl.content;
    const selfOnlyHost = document.importNode(host, { selfOnly: true });
    const selfOnlyTemplate = document.importNode(tpl, { selfOnly: true });
    // Negative control: the default deep import still copies children and content.
    const deepHost = document.importNode(host, true);
    const deepTemplate = deepHost.querySelector("#tpl") as HTMLTemplateElement | null;

    const pi = document.createProcessingInstruction("target", "data");
    const importedPi = document.importNode(pi);

    return {
      importedContentChildren: imported.childNodes.length,
      importedInnerTarget: importedInner?.content.querySelector("#innerTarget")?.id ?? null,
      importedInnerText: importedInner?.content.querySelector("#innerTarget")?.textContent ?? null,
      importedInnerIsCopy:
        importedInner?.content.querySelector("#innerTarget") !==
        sourceInner.content.querySelector("#innerTarget"),
      sourceInnerTarget: sourceInner.content.querySelector("#innerTarget")?.id ?? null,
      selfOnlyHostChildren: selfOnlyHost.childNodes.length,
      selfOnlyTemplateContent: selfOnlyTemplate.content.childNodes.length,
      deepHostChildren: deepHost.childNodes.length,
      deepTemplateTarget: deepTemplate?.content.querySelector("#deep")?.id ?? null,
      importedPi: {
        nodeType: importedPi.nodeType,
        target: importedPi.target,
        data: importedPi.data,
        isCopy: importedPi !== pi,
      },
    };
  });

  expect(result).toEqual({
    importedContentChildren: 1,
    importedInnerTarget: "innerTarget",
    importedInnerText: "x",
    importedInnerIsCopy: true,
    sourceInnerTarget: "innerTarget",
    selfOnlyHostChildren: 0,
    selfOnlyTemplateContent: 0,
    deepHostChildren: 2,
    deepTemplateTarget: "deep",
    importedPi: { nodeType: 7, target: "target", data: "data", isCopy: true },
  });
});

test("slots exclude ProcessingInstruction children and keep Element and Text", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const label = (n: Node): string => (n instanceof Element ? n.id || n.nodeName : n.nodeName);

    const host = document.createElement("div");
    document.body.append(host);
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = "<slot></slot>";

    const text = document.createTextNode("text");
    const element = document.createElement("span");
    element.id = "element";
    const pi = document.createProcessingInstruction("target", "data");
    const comment = document.createComment("comment");
    host.append(text, element, pi, comment);

    const slot = root.querySelector("slot") as HTMLSlotElement;
    return {
      hostChildTypes: Array.from(host.childNodes).map((n) => n.nodeType),
      direct: slot.assignedNodes().map(label),
      flatten: slot.assignedNodes({ flatten: true }).map(label),
      elements: slot.assignedElements().map((n) => n.id),
    };
  });

  expect(result.hostChildTypes).toEqual([3, 1, 7, 8]);
  expect(result.direct).toEqual(["#text", "element"]);
  expect(result.flatten).toEqual(["#text", "element"]);
  expect(result.elements).toEqual(["element"]);
});

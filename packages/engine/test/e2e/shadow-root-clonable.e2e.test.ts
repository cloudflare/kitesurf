// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the ShadowRoot options (clonable, delegatesFocus, serializable), cloning a clonable
// root from cloneNode in both modes, and declarative roots created by setHTMLUnsafe and by
// parsing inside a <template>'s content.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("ShadowRoot options and clonable shadow roots", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html>
<template id="test">
  <div id="host">
    <template shadowrootmode=open><input></template>
  </div>
</template>`,
    { waitUntil: "domcontentloaded" },
  );

  const got = await page.evaluate(() => {
    const attempt = (fn: () => unknown): string => {
      try {
        fn();
        return "ok";
      } catch (e) {
        return (e as DOMException).name;
      }
    };

    const div = document.createElement("div");
    const root = div.attachShadow({ mode: "open", clonable: true });
    root.innerHTML = "<input><div><span></span></div>";
    const deep = div.cloneNode(true) as HTMLElement;
    const shallow = div.cloneNode(false) as HTMLElement;

    const notClonable = document.createElement("div");
    const notClonableRoot = notClonable.attachShadow({ mode: "open", clonable: false });
    notClonableRoot.appendChild(document.createElement("input"));

    const omitted = document.createElement("div");
    const omittedRoot = omitted.attachShadow({ mode: "open" });
    omittedRoot.appendChild(document.createElement("input"));

    const closedHost = document.createElement("div");
    const closedRoot = closedHost.attachShadow({ mode: "closed", clonable: true });
    closedRoot.appendChild(document.createElement("input"));
    const closedClone = closedHost.cloneNode(true) as HTMLElement;

    const declarative = document.createElement("div");
    declarative.setHTMLUnsafe("<div><template shadowrootmode=open><input></template></div>");
    const declarativeRoot = declarative.firstElementChild!.shadowRoot!;
    const declarativeClone = declarative.cloneNode(true) as HTMLElement;

    const declarativeClonable = document.createElement("div");
    declarativeClonable.setHTMLUnsafe(
      "<div><template shadowrootmode=open shadowrootclonable><input></template></div>",
    );
    const declarativeClonableRoot = declarativeClonable.firstElementChild!.shadowRoot!;
    const declarativeClonableClone = declarativeClonable.cloneNode(true) as HTMLElement;
    const clonedDeclarativeRoot = declarativeClonableClone.firstElementChild?.shadowRoot ?? null;

    const flagsHost = document.createElement("div");
    const flagsRoot = flagsHost.attachShadow({
      mode: "open",
      clonable: true,
      delegatesFocus: true,
      serializable: true,
    });
    const flagsClone = flagsHost.cloneNode(true) as HTMLElement;

    const serializableHost = document.createElement("div");
    serializableHost.setHTMLUnsafe(
      "<div><template shadowrootmode=open shadowrootserializable shadowrootdelegatesfocus><input></template></div>",
    );
    const serializableRoot = serializableHost.firstElementChild!.shadowRoot!;

    const rootSetHost = document.createElement("div");
    const rootSetRoot = rootSetHost.attachShadow({
      mode: "open",
      clonable: true,
      serializable: true,
    });
    rootSetRoot.setHTMLUnsafe(
      '<div id="nested"><template shadowrootmode=open shadowrootclonable><b>nested</b></template></div>',
    );
    const nestedRoot = rootSetRoot.querySelector("#nested")?.shadowRoot ?? null;
    const rootSetClone = rootSetHost.cloneNode(true) as HTMLElement;
    const clonedNested = rootSetClone.shadowRoot?.querySelector("#nested") ?? null;
    const clonedNestedRoot = clonedNested?.shadowRoot ?? null;

    const plain = document.createElement("div");
    plain.innerHTML = "<div><template shadowrootmode=open><input></template></div>";

    const template = document.querySelector<HTMLTemplateElement>("#test")!;
    const templateHost = template.content.querySelector<HTMLElement>("#host")!;
    const templateClone = template.content.cloneNode(true) as DocumentFragment;

    return {
      clonableRoot: root.clonable,
      deepClonable: deep.shadowRoot?.clonable ?? null,
      deepChildCount: deep.shadowRoot?.children.length ?? -1,
      deepFirstChild: deep.shadowRoot?.children[0]?.localName ?? null,
      deepGrandchild: deep.shadowRoot?.children[1]?.firstElementChild?.localName ?? null,
      shallowClonable: shallow.shadowRoot?.clonable ?? null,
      shallowChildCount: shallow.shadowRoot?.children.length ?? -1,
      shallowFirstChild: shallow.shadowRoot?.children[0]?.localName ?? null,
      shallowGrandchild: shallow.shadowRoot?.children[1]?.firstElementChild?.localName ?? null,
      notClonableFlag: notClonableRoot.clonable,
      notClonableClone: (notClonable.cloneNode(true) as HTMLElement).shadowRoot === null,
      omittedFlag: omittedRoot.clonable,
      omittedClone: (omitted.cloneNode(true) as HTMLElement).shadowRoot === null,
      closedFlag: closedRoot.clonable,
      closedCloneHidden: closedClone.shadowRoot === null,
      closedCloneHasRoot: attempt(() => closedClone.attachShadow({ mode: "open" })),
      declarativeExists: !!declarativeRoot,
      declarativeFlag: declarativeRoot.clonable,
      declarativeClone: declarativeClone.firstElementChild!.shadowRoot === null,
      declarativeClonableFlag: declarativeClonableRoot.clonable,
      declarativeClonableCloneExists: !!clonedDeclarativeRoot,
      declarativeClonableChild: clonedDeclarativeRoot?.children[0]?.localName ?? null,
      flagsDelegatesFocus: flagsRoot.delegatesFocus,
      flagsSerializable: flagsRoot.serializable,
      cloneDelegatesFocus: flagsClone.shadowRoot?.delegatesFocus ?? null,
      cloneSerializable: flagsClone.shadowRoot?.serializable ?? null,
      cloneClonable: flagsClone.shadowRoot?.clonable ?? null,
      declarativeSerializable: serializableRoot.serializable,
      declarativeDelegatesFocus: serializableRoot.delegatesFocus,
      declarativeSerializableClonable: serializableRoot.clonable,
      rootSetNested: !!nestedRoot,
      rootSetNestedClonable: nestedRoot?.clonable ?? null,
      rootSetCloneNested: !!clonedNestedRoot,
      rootSetCloneNestedClonable: clonedNestedRoot?.clonable ?? null,
      rootSetCloneNestedText: clonedNestedRoot?.querySelector("b")?.textContent ?? null,
      rootSetCloneSerializable: rootSetClone.shadowRoot?.serializable ?? null,
      innerHTMLKeptTemplate: plain.querySelector("template") !== null,
      innerHTMLNoShadow: plain.firstElementChild!.shadowRoot === null,
      templateHostShadow: !!templateHost.shadowRoot,
      templateCloneNoShadow: templateClone.querySelector("#host")!.shadowRoot === null,
      shadowRootCloneError: attempt(() => root.cloneNode()),
    };
  });

  expect(got).toEqual({
    clonableRoot: true,
    deepClonable: true,
    deepChildCount: 2,
    deepFirstChild: "input",
    deepGrandchild: "span",
    shallowClonable: true,
    shallowChildCount: 2,
    shallowFirstChild: "input",
    shallowGrandchild: "span",
    notClonableFlag: false,
    notClonableClone: true,
    omittedFlag: false,
    omittedClone: true,
    closedFlag: true,
    closedCloneHidden: true,
    closedCloneHasRoot: "NotSupportedError",
    declarativeExists: true,
    declarativeFlag: false,
    declarativeClone: true,
    declarativeClonableFlag: true,
    declarativeClonableCloneExists: true,
    declarativeClonableChild: "input",
    flagsDelegatesFocus: true,
    flagsSerializable: true,
    cloneDelegatesFocus: true,
    cloneSerializable: true,
    cloneClonable: true,
    declarativeSerializable: true,
    declarativeDelegatesFocus: true,
    declarativeSerializableClonable: false,
    rootSetNested: true,
    rootSetNestedClonable: true,
    rootSetCloneNested: true,
    rootSetCloneNestedClonable: true,
    rootSetCloneNestedText: "nested",
    rootSetCloneSerializable: true,
    innerHTMLKeptTemplate: true,
    innerHTMLNoShadow: true,
    templateHostShadow: true,
    templateCloneNoShadow: true,
    shadowRootCloneError: "NotSupportedError",
  });
});

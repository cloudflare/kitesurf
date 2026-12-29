// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Scans classic scripts for top-level declarations used by the Wind globalizer.

import {
  arrayPop,
  arrayPush,
  jsonStringify,
  NativeSet,
  regExpExec,
  setAdd,
  setHas,
  stringCharAt,
  stringCharCodeAt,
  stringIndexOf,
  stringSlice,
} from "./intrinsics.ts";

export interface TopLevelDeclScan {
  names: string[];
  varSites: number[];
  varNames: string[];
  varSiteNames: string[][];
  lexicalSites: number[];
  lexicalNames: string[];
  classSites: number[];
  classNames: string[];
  // Index just past each class body's closing brace, parallel to classSites.
  classEnds: number[];
  // Index of each function declaration's name, parallel to functionNames. Only a
  // declaration in statement position is listed; a function expression is not.
  functionNameSites: number[];
  functionNames: string[];
  // Set when the scan meets a closer at depth 0, which valid top-level code never does.
  // A template literal with a nested `${}` desyncs the string handling, so later
  // declarations may be misread; callers must not rewrite names from such a scan.
  unreliable: boolean;
}

type TopLevelKeyword = "var" | "let" | "const" | "function" | "class";
type Quote = '"' | "'" | "`";

// A page can bring megabytes of script. These jump over text in one native step where the scan
// has nothing to look at.
const WORD_RUN = /[\w$]+/y;
const NESTED_RUN = /[^"'`/{}()[\]]+/y;
const INITIALIZER_RUN = /[^"'`/{}()[\],;\n]+/y;
const STRING_RUNS: Record<Quote, RegExp> = {
  '"': /[^"\\]+/y,
  "'": /[^'\\]+/y,
  "`": /[^`\\]+/y,
};
const LINE_BREAK = /[\n\r\u2028\u2029]/;
const WHITESPACE_CHAR = /\s/;
const WORD_CHAR = /[\w$]/;
const LOWERCASE_LETTER = /[a-z]/;
const DIGIT_START = /^\d/;
const IDENTIFIER_PATTERN = /[a-zA-Z_$][\w$]*/y;
const CONTINUES_EXPRESSION_PATTERN = /^(?:in|instanceof)(?![\w$])/;
const REGEX_CONTEXT_CHARS = "([.+-*/%,?=<>&|^`";
// Words after which a `function` or `class` keyword is an operand, or the body of a
// braceless `do` or `else`, not a statement of its own.
const REGEX_AFTER_WORD = new NativeSet([
  "return",
  "typeof",
  "instanceof",
  "in",
  "new",
  "delete",
  "void",
  "throw",
  "case",
  "do",
  "else",
]);
const OPERAND_AFTER_WORD = new NativeSet([...REGEX_AFTER_WORD, "await", "yield", "extends", "of"]);
const CONTROL_HEAD_WORDS = new NativeSet(["if", "while", "for", "with"]);

function isWhitespaceAt(source: string, index: number): boolean {
  return regExpExec(WHITESPACE_CHAR, stringCharAt(source, index)) !== null;
}

function isWordChar(character: string): boolean {
  return regExpExec(WORD_CHAR, character) !== null;
}

/** The index after the text that `run` matches at `start`, or `start` without a match. */
function runEnd(run: RegExp, source: string, start: number): number {
  run.lastIndex = start;
  return regExpExec(run, source) !== null ? run.lastIndex : start;
}

/** The index after the string that opened before `start`, or the end of an unclosed one. */
function stringEnd(source: string, start: number, quote: Quote): number {
  let position = start;
  while (position < source.length) {
    position = runEnd(STRING_RUNS[quote], source, position);
    if (source[position] === quote) return position + 1;
    if (source[position] === "\\") position += 2;
  }
  return position;
}

// This bounded scan recognizes common top-level declarations; it is not a JavaScript parser.
export function extractTopLevelDecls(source: string): TopLevelDeclScan {
  const names: string[] = [];
  const seen = new NativeSet<string>();
  const varSites: number[] = [];
  const varNames: string[] = [];
  const varSeen = new NativeSet<string>();
  const varSiteNames: string[][] = [];
  const lexicalSites: number[] = [];
  const lexicalNames: string[] = [];
  const classSites: number[] = [];
  const classNames: string[] = [];
  const classEnds: number[] = [];
  const functionNameSites: number[] = [];
  const functionNames: string[] = [];
  const sourceLength = source.length;
  let sourceOffset = 0;
  let braceDepth = 0;
  let parenDepth = 0;
  let bracketDepth = 0;
  let unreliable = false;
  const ASCII_LOWERCASE_START_CHAR_CODE = 0x61;
  const ASCII_LOWERCASE_END_CHAR_CODE = 0x7a;
  const ASCII_UPPERCASE_START_CHAR_CODE = 0x41;
  const ASCII_UPPERCASE_END_CHAR_CODE = 0x5a;
  const ASCII_DIGIT_START_CHAR_CODE = 0x30;
  const ASCII_DIGIT_END_CHAR_CODE = 0x39;
  const ASCII_UNDERSCORE_CHAR_CODE = 0x5f;
  const ASCII_DOLLAR_SIGN_CHAR_CODE = 0x24;

  function isAtTopLevel() {
    return braceDepth === 0 && parenDepth === 0 && bracketDepth === 0;
  }
  function isAtomStart(sourceIndex: number): boolean {
    if (sourceIndex === 0) return true;
    const previousCharCode = stringCharCodeAt(source, sourceIndex - 1);
    return !(
      (previousCharCode >= ASCII_LOWERCASE_START_CHAR_CODE &&
        previousCharCode <= ASCII_LOWERCASE_END_CHAR_CODE) ||
      (previousCharCode >= ASCII_UPPERCASE_START_CHAR_CODE &&
        previousCharCode <= ASCII_UPPERCASE_END_CHAR_CODE) ||
      (previousCharCode >= ASCII_DIGIT_START_CHAR_CODE &&
        previousCharCode <= ASCII_DIGIT_END_CHAR_CODE) ||
      previousCharCode === ASCII_UNDERSCORE_CHAR_CODE ||
      previousCharCode === ASCII_DOLLAR_SIGN_CHAR_CODE
    );
  }
  function readIdentifier(startIndex: number): { name: string; end: number } | null {
    IDENTIFIER_PATTERN.lastIndex = startIndex;
    const match = regExpExec(IDENTIFIER_PATTERN, source);
    const name = match?.[0];
    if (!match || name === undefined || match.index !== startIndex) return null;
    return { name, end: startIndex + name.length };
  }
  function skipDeclarationTrivia(startIndex: number): number {
    let position = startIndex;
    while (position < sourceLength) {
      const character = source[position];
      if (character === " " || character === "\t" || character === "\n" || character === "\r") {
        position++;
        continue;
      }
      if (character === "/" && source[position + 1] === "*") {
        const commentEnd = stringIndexOf(source, "*/", position + 2);
        if (commentEnd < 0) return sourceLength;
        position = commentEnd + 2;
        continue;
      }
      if (character === "/" && source[position + 1] === "/") {
        const newlineIndex = stringIndexOf(source, "\n", position);
        if (newlineIndex < 0) return sourceLength;
        position = newlineIndex + 1;
        continue;
      }
      break;
    }
    return position;
  }
  function isPropertyName(wordStart: number): boolean {
    if (stringCharAt(source, wordStart - 1) === "#") return true;
    let previousIndex = wordStart - 1;
    while (previousIndex >= 0 && isWhitespaceAt(source, previousIndex)) previousIndex--;
    return (
      stringCharAt(source, previousIndex) === "." && stringCharAt(source, previousIndex - 1) !== "."
    );
  }
  function regexEnd(slashIndex: number): number {
    let previousIndex = slashIndex - 1;
    while (previousIndex >= 0 && isWhitespaceAt(source, previousIndex)) previousIndex--;
    if (previousIndex >= 0) {
      const previousCharacter = stringCharAt(source, previousIndex);
      if (isWordChar(previousCharacter)) {
        let previousWordStart = previousIndex;
        while (previousWordStart > 0 && isWordChar(stringCharAt(source, previousWordStart - 1))) {
          previousWordStart--;
        }
        if (
          !setHas(REGEX_AFTER_WORD, stringSlice(source, previousWordStart, previousIndex + 1)) ||
          isPropertyName(previousWordStart)
        ) {
          return -1;
        }
      } else if (
        previousCharacter === ")" ||
        previousCharacter === "]" ||
        previousCharacter === '"' ||
        previousCharacter === "'" ||
        previousCharacter === "`"
      ) {
        return -1;
      } else if (
        (previousCharacter === "+" || previousCharacter === "-") &&
        stringCharAt(source, previousIndex - 1) === previousCharacter
      ) {
        return -1;
      }
    }
    let position = slashIndex + 1;
    let insideCharacterClass = false;
    let hasClosingSlash = false;
    while (position < sourceLength) {
      const character = stringCharAt(source, position);
      if (character === "\\") {
        position += 2;
        continue;
      }
      if (character === "\n") return -1;
      if (insideCharacterClass) {
        if (character === "]") insideCharacterClass = false;
      } else if (character === "[") insideCharacterClass = true;
      else if (character === "/") {
        position++;
        hasClosingSlash = true;
        break;
      }
      position++;
    }
    if (!hasClosingSlash) return -1;
    while (
      position < sourceLength &&
      regExpExec(LOWERCASE_LETTER, stringCharAt(source, position)) !== null
    ) {
      position++;
    }
    return position;
  }
  function consumeKeywordAt(sourceIndex: number, keyword: string): boolean {
    if (stringSlice(source, sourceIndex, sourceIndex + keyword.length) !== keyword) return false;
    if (!isAtomStart(sourceIndex)) return false;
    const nextCharacterCode = stringCharCodeAt(source, sourceIndex + keyword.length);
    const nextIsIdentifierCharacter =
      (nextCharacterCode >= ASCII_LOWERCASE_START_CHAR_CODE &&
        nextCharacterCode <= ASCII_LOWERCASE_END_CHAR_CODE) ||
      (nextCharacterCode >= ASCII_UPPERCASE_START_CHAR_CODE &&
        nextCharacterCode <= ASCII_UPPERCASE_END_CHAR_CODE) ||
      (nextCharacterCode >= ASCII_DIGIT_START_CHAR_CODE &&
        nextCharacterCode <= ASCII_DIGIT_END_CHAR_CODE) ||
      nextCharacterCode === ASCII_UNDERSCORE_CHAR_CODE ||
      nextCharacterCode === ASCII_DOLLAR_SIGN_CHAR_CODE;
    return !nextIsIdentifierCharacter;
  }

  function addName(name: string): void {
    if (setHas(seen, name)) return;
    setAdd(seen, name);
    arrayPush(names, name);
  }

  function skipInitializer(startIndex: number): number {
    let position = startIndex;
    let initializerBraceDepth = 0;
    let initializerParenDepth = 0;
    let initializerBracketDepth = 0;
    while (position < sourceLength) {
      const nested = initializerBraceDepth + initializerParenDepth + initializerBracketDepth > 0;
      position = runEnd(nested ? NESTED_RUN : INITIALIZER_RUN, source, position);
      const character = source[position];
      if (character === undefined) break;
      if (character === '"' || character === "'" || character === "`") {
        position = stringEnd(source, position + 1, character);
        continue;
      }
      if (character === "/" && source[position + 1] === "/") {
        const newlineIndex = stringIndexOf(source, "\n", position);
        position = newlineIndex < 0 ? sourceLength : newlineIndex + 1;
        continue;
      }
      if (character === "/" && source[position + 1] === "*") {
        const commentEnd = stringIndexOf(source, "*/", position + 2);
        position = commentEnd < 0 ? sourceLength : commentEnd + 2;
        continue;
      }
      if (character === "/") {
        const regexEndPosition = regexEnd(position);
        if (regexEndPosition > 0) {
          position = regexEndPosition;
          continue;
        }
      }
      if (character === "{") {
        initializerBraceDepth++;
        position++;
        continue;
      }
      if (character === "}") {
        if (initializerBraceDepth > 0) initializerBraceDepth--;
        else break;
        position++;
        continue;
      }
      if (character === "(") {
        initializerParenDepth++;
        position++;
        continue;
      }
      if (character === ")") {
        if (initializerParenDepth > 0) initializerParenDepth--;
        position++;
        continue;
      }
      if (character === "[") {
        initializerBracketDepth++;
        position++;
        continue;
      }
      if (character === "]") {
        if (initializerBracketDepth > 0) initializerBracketDepth--;
        position++;
        continue;
      }
      if (
        initializerBraceDepth === 0 &&
        initializerParenDepth === 0 &&
        initializerBracketDepth === 0 &&
        (character === "," || character === ";" || character === "\n")
      ) {
        break;
      }
      position++;
    }
    return position;
  }

  function scanVariableDeclaration(
    keyword: "var" | "let" | "const",
    keywordStart: number,
    startIndex: number,
  ): number {
    const canStripVarDeclaration = keyword === "var" && readIdentifier(startIndex) !== null;
    // A lexical declaration becomes `var`, which keeps a destructuring pattern valid and
    // shares the binding with later scripts through the wrapper function.
    const isLexical = keyword !== "var";
    const namesAtVarSite: string[] = [];
    if (canStripVarDeclaration) {
      arrayPush(varSites, keywordStart);
      arrayPush(varSiteNames, namesAtVarSite);
    }
    if (isLexical) arrayPush(lexicalSites, keywordStart);
    let position = startIndex;
    while (position < sourceLength) {
      position = skipDeclarationTrivia(position);
      const identifier = readIdentifier(position);
      if (!identifier) break;
      addName(identifier.name);
      if (keyword !== "var") arrayPush(lexicalNames, identifier.name);
      if (canStripVarDeclaration) {
        arrayPush(namesAtVarSite, identifier.name);
        if (!setHas(varSeen, identifier.name)) {
          setAdd(varSeen, identifier.name);
          arrayPush(varNames, identifier.name);
        }
      }
      position = skipInitializer(identifier.end);
      if (source[position] !== ",") break;
      position++;
    }
    return position;
  }

  // Index just past a class body's closing brace, so `class A {}` can become
  // `A = class A {};`: the semicolon keeps a following `(` from calling the class.
  function skipClassBody(startIndex: number): number {
    let position = startIndex;
    let parenDepth = 0;
    let bracketDepth = 0;
    let braceDepth = 0;
    while (position < sourceLength) {
      position = runEnd(NESTED_RUN, source, position);
      const character = source[position];
      if (character === '"' || character === "'" || character === "`") {
        position = stringEnd(source, position + 1, character);
        continue;
      }
      if (character === "/" && source[position + 1] === "/") {
        const newlineIndex = stringIndexOf(source, "\n", position);
        position = newlineIndex < 0 ? sourceLength : newlineIndex + 1;
        continue;
      }
      if (character === "/" && source[position + 1] === "*") {
        const commentEnd = stringIndexOf(source, "*/", position + 2);
        position = commentEnd < 0 ? sourceLength : commentEnd + 2;
        continue;
      }
      if (character === "/") {
        const regexEndPosition = regexEnd(position);
        if (regexEndPosition > 0) {
          position = regexEndPosition;
          continue;
        }
      }
      if (character === "(") parenDepth++;
      else if (character === ")") {
        if (parenDepth > 0) parenDepth--;
      } else if (character === "[") bracketDepth++;
      else if (character === "]") {
        if (bracketDepth > 0) bracketDepth--;
      } else if (character === "{") {
        // Heritage or parameters can hold `{}` (`extends mixin({})`, `function f(a = {})`);
        // the body starts at the first `{` outside `()` / `[]`, and every `{` inside it counts.
        if (braceDepth > 0 || (parenDepth === 0 && bracketDepth === 0)) braceDepth++;
      } else if (character === "}") {
        if (braceDepth > 0) {
          braceDepth--;
          position++;
          if (braceDepth === 0 && parenDepth === 0 && bracketDepth === 0) return position;
          continue;
        }
      }
      position++;
    }
    unreliable = true;
    return sourceLength;
  }

  // The last token before the scan position, and whether a line break follows it. A
  // `function` or `class` keyword starts a declaration only where a statement can start;
  // elsewhere (`x = function f(){}`, `!function f(){}()`) it starts an expression.
  // https://tc39.es/ecma262/#sec-expression-statement
  let previousToken: { kind: "none" | "punct" | "word" | "value"; text: string } = {
    kind: "none",
    text: "",
  };
  let lineBreakAfterPreviousToken = false;
  // The word before each open parenthesis, so `if (a) function f(){}` is told apart from
  // `f()` followed by a line break.
  const wordBeforeOpenParen: string[] = [];
  let previousParenClosedControlHead = false;
  function noteToken(kind: "punct" | "word" | "value", text: string): void {
    previousToken = { kind, text };
    lineBreakAfterPreviousToken = false;
  }
  function atStatementStart(): boolean {
    const { kind, text } = previousToken;
    if (kind === "none") return true;
    if (kind === "punct") {
      if (text === ";" || text === "}") return true;
      // A line break after a complete expression ends that statement (automatic
      // semicolon insertion); after `if (...)` the keyword is the if body instead.
      if (text === ")") return lineBreakAfterPreviousToken && !previousParenClosedControlHead;
      if (text === "]") return lineBreakAfterPreviousToken;
      return false;
    }
    if (kind === "word" && setHas(OPERAND_AFTER_WORD, text)) return false;
    return lineBreakAfterPreviousToken;
  }

  // `async function` on one line; a line break after `async` makes it an identifier.
  function asyncFunctionKeywordAt(sourceIndex: number): number | null {
    if (!consumeKeywordAt(sourceIndex, "async")) return null;
    let position = sourceIndex + "async".length;
    while (source[position] === " " || source[position] === "\t") position++;
    return consumeKeywordAt(position, "function") ? position : null;
  }

  function declarationKeywordAt(
    sourceIndex: number,
  ): { keyword: TopLevelKeyword; keywordStart: number } | null {
    if (consumeKeywordAt(sourceIndex, "var")) return { keyword: "var", keywordStart: sourceIndex };
    if (consumeKeywordAt(sourceIndex, "let")) return { keyword: "let", keywordStart: sourceIndex };
    if (consumeKeywordAt(sourceIndex, "const")) {
      return { keyword: "const", keywordStart: sourceIndex };
    }
    if (!atStatementStart()) return null;
    if (consumeKeywordAt(sourceIndex, "function")) {
      return { keyword: "function", keywordStart: sourceIndex };
    }
    const asyncFunctionStart = asyncFunctionKeywordAt(sourceIndex);
    if (asyncFunctionStart !== null)
      return { keyword: "function", keywordStart: asyncFunctionStart };
    if (consumeKeywordAt(sourceIndex, "class"))
      return { keyword: "class", keywordStart: sourceIndex };
    return null;
  }

  function consumeDeclaration(keyword: TopLevelKeyword, keywordStart: number): number | null {
    let position = skipDeclarationTrivia(keywordStart + keyword.length);
    if (keyword === "function" && source[position] === "*") {
      position++;
      position = skipDeclarationTrivia(position);
    }
    if (keyword === "var" || keyword === "let" || keyword === "const") {
      return scanVariableDeclaration(keyword, keywordStart, position);
    }
    const identifier = readIdentifier(position);
    if (!identifier) return null;
    addName(identifier.name);
    if (keyword === "class") {
      arrayPush(classSites, keywordStart);
      arrayPush(classNames, identifier.name);
      // The rewrite assigns the class to this name, so the wrapper must declare it:
      // in a strict inserted script an assignment to an undeclared name throws.
      arrayPush(lexicalNames, identifier.name);
      const bodyEnd = skipClassBody(identifier.end);
      arrayPush(classEnds, bodyEnd);
      return bodyEnd;
    }
    if (keyword === "function") {
      arrayPush(functionNameSites, position);
      arrayPush(functionNames, identifier.name);
      return skipClassBody(identifier.end);
    }
    return identifier.end;
  }

  while (sourceOffset < sourceLength) {
    // The bracket that closes a nested part is the previous token for what follows it.
    if (!isAtTopLevel()) sourceOffset = runEnd(NESTED_RUN, source, sourceOffset);
    const currentChar = source[sourceOffset];
    if (currentChar === undefined) break;
    if (regExpExec(LINE_BREAK, currentChar) !== null) lineBreakAfterPreviousToken = true;
    if (
      currentChar === " " ||
      currentChar === "\t" ||
      currentChar === "\n" ||
      currentChar === "\r"
    ) {
      sourceOffset++;
      continue;
    }
    if (currentChar === '"' || currentChar === "'" || currentChar === "`") {
      sourceOffset = stringEnd(source, sourceOffset + 1, currentChar);
      noteToken("value", "");
      continue;
    }
    if (currentChar === "/" && source[sourceOffset + 1] === "/") {
      const newlineIndex = stringIndexOf(source, "\n", sourceOffset);
      sourceOffset = newlineIndex < 0 ? sourceLength : newlineIndex;
      continue;
    }
    if (currentChar === "/" && source[sourceOffset + 1] === "*") {
      const commentEnd = stringIndexOf(source, "*/", sourceOffset + 2);
      if (commentEnd < 0) break;
      if (regExpExec(LINE_BREAK, stringSlice(source, sourceOffset, commentEnd)) !== null) {
        lineBreakAfterPreviousToken = true;
      }
      sourceOffset = commentEnd + 2;
      continue;
    }
    if (currentChar === "/") {
      const regexEndPosition = regexEnd(sourceOffset);
      if (regexEndPosition > 0) {
        sourceOffset = regexEndPosition;
        noteToken("value", "");
        continue;
      }
    }
    if (currentChar === "{") {
      braceDepth++;
      sourceOffset++;
      noteToken("punct", "{");
      continue;
    }
    if (currentChar === "}") {
      if (braceDepth > 0) braceDepth--;
      else unreliable = true;
      sourceOffset++;
      noteToken("punct", "}");
      continue;
    }
    if (currentChar === "(") {
      parenDepth++;
      arrayPush(wordBeforeOpenParen, previousToken.kind === "word" ? previousToken.text : "");
      sourceOffset++;
      noteToken("punct", "(");
      continue;
    }
    if (currentChar === ")") {
      if (parenDepth > 0) parenDepth--;
      else unreliable = true;
      previousParenClosedControlHead = setHas(
        CONTROL_HEAD_WORDS,
        arrayPop(wordBeforeOpenParen) ?? "",
      );
      sourceOffset++;
      noteToken("punct", ")");
      continue;
    }
    if (currentChar === "[") {
      bracketDepth++;
      sourceOffset++;
      noteToken("punct", "[");
      continue;
    }
    if (currentChar === "]") {
      if (bracketDepth > 0) bracketDepth--;
      else unreliable = true;
      sourceOffset++;
      noteToken("punct", "]");
      continue;
    }
    if (isAtTopLevel()) {
      const declaration = declarationKeywordAt(sourceOffset);
      if (declaration !== null) {
        const declarationEnd = consumeDeclaration(declaration.keyword, declaration.keywordStart);
        if (declarationEnd !== null) {
          sourceOffset = declarationEnd;
          // A declaration ends a statement; a variable declaration may continue with `,` or `;`.
          const endsStatement =
            declaration.keyword === "function" || declaration.keyword === "class";
          noteToken(endsStatement ? "punct" : "value", endsStatement ? "}" : "");
          continue;
        }
      }
    }
    // A whole word or number at once, so a keyword inside an identifier is never seen.
    const wordEnd = isAtomStart(sourceOffset)
      ? runEnd(WORD_RUN, source, sourceOffset)
      : sourceOffset;
    if (wordEnd > sourceOffset) {
      const word = stringSlice(source, sourceOffset, wordEnd);
      noteToken(regExpExec(DIGIT_START, word) !== null ? "value" : "word", word);
      sourceOffset = wordEnd;
      continue;
    }
    noteToken("punct", currentChar);
    sourceOffset++;
  }
  return {
    names,
    varSites,
    varNames,
    varSiteNames,
    lexicalSites,
    lexicalNames,
    classSites,
    classNames,
    classEnds,
    functionNameSites,
    functionNames,
    unreliable,
  };
}

export function predeclareVarsHead(
  names: readonly string[],
  global: string,
  ownBindings = false,
): string {
  if (names.length === 0) return "";
  // `ownBindings` is for a caller whose `global` is the real one, where a name the page can see is
  // an own property and a `var` must shadow an inherited name. The other callers see a wrapper
  // whose inherited names are the page's globals, so there only an absent name may be created.
  const absent = ownBindings
    ? `${global}[gn] = undefined;`
    : `if (!(gn in ${global})) ${global}[gn] = undefined;`;
  return `(function (names) { for (var gi = 0; gi < names.length; gi++) { try { var gn = names[gi]; var gd = Object.getOwnPropertyDescriptor(${global}, gn); if (!gd) { ${absent} continue; } var gSwallows = (gd.get || gd.set) ? !gd.set : gd.writable === false; if (gSwallows && gd.configurable) Object.defineProperty(${global}, gn, { value: ${global}[gn], writable: true, enumerable: true, configurable: true }); } catch (ge) {} } })(${jsonStringify(names)});`;
}

export function hasUseStrictDirective(source: string): boolean {
  const sourceLength = source.length;
  let position = 0;
  let newline = false;
  const skipTrivia = (): void => {
    newline = false;
    while (position < sourceLength) {
      const character = stringCharAt(source, position);
      if (
        character === "\n" ||
        character === "\r" ||
        character === "\u2028" ||
        character === "\u2029"
      ) {
        newline = true;
        position++;
        continue;
      }
      if (regExpExec(WHITESPACE_CHAR, character) !== null) {
        position++;
        continue;
      }
      if (character === "/" && stringCharAt(source, position + 1) === "/") {
        while (
          position < sourceLength &&
          regExpExec(LINE_BREAK, stringCharAt(source, position)) === null
        ) {
          position++;
        }
        continue;
      }
      if (character === "/" && stringCharAt(source, position + 1) === "*") {
        const commentEnd = stringIndexOf(source, "*/", position + 2);
        if (commentEnd < 0) {
          position = sourceLength;
          return;
        }
        if (regExpExec(LINE_BREAK, stringSlice(source, position + 2, commentEnd)) !== null) {
          newline = true;
        }
        position = commentEnd + 2;
        continue;
      }
      return;
    }
  };
  for (;;) {
    skipTrivia();
    const quote = stringCharAt(source, position);
    if (quote !== '"' && quote !== "'") return false;
    let stringEndIndex = position + 1;
    while (stringEndIndex < sourceLength && stringCharAt(source, stringEndIndex) !== quote) {
      const character = stringCharAt(source, stringEndIndex);
      if (character === "\n" || character === "\r") return false;
      stringEndIndex += character === "\\" ? 2 : 1;
    }
    if (stringEndIndex >= sourceLength) return false;
    const directive = stringSlice(source, position + 1, stringEndIndex) === "use strict";
    position = stringEndIndex + 1;
    skipTrivia();
    const nextCharacter = stringCharAt(source, position);
    if (nextCharacter === ";") position++;
    else if (position < sourceLength && !(newline && !continuesExpression(source, position))) {
      return false;
    }
    if (directive) return true;
  }
}

function continuesExpression(source: string, position: number): boolean {
  const REGEX_CONTEXT_LOOKAHEAD_CHARACTERS = 11;
  const character = stringCharAt(source, position);
  if (character === "!") return stringCharAt(source, position + 1) === "=";
  if (stringIndexOf(REGEX_CONTEXT_CHARS, character) >= 0) return true;
  return (
    regExpExec(
      CONTINUES_EXPRESSION_PATTERN,
      stringSlice(source, position, position + REGEX_CONTEXT_LOOKAHEAD_CHARACTERS),
    ) !== null
  );
}

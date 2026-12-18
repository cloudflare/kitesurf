// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! GLSL ES 1.00 / 3.00 preprocessor.
//! Strips comments and line continuations, then processes `#version`, `#define`/`#undef`
//! (object- and function-like, with `##` pasting), the conditional family with `defined(X)`
//! and integer expressions, `#error`, `#extension`, and the ignored `#pragma` and `#line`.

use std::collections::HashMap;

use crate::shader::extensions::{ExtensionTimeline, ShaderExtensions};
use crate::shader::lex::{lex_into, Tok, Tokens};

/// Nested macro expansion stops here, which also bounds pathological sources.
const MAX_MACRO_DEPTH: usize = 32;
/// Most tokens a preprocessed source may emit, so a macro bomb fails instead of exhausting memory.
const MAX_PP_TOKENS: usize = 250_000;
/// Most bytes a preprocessed source may produce, so a macro repeated across lines stays bounded.
const MAX_PREPROCESSED_BYTES: usize = 2 * 1024 * 1024;
/// Most macro invocations one preprocessed source may spend, `#if`/`#elif` included, which bounds
/// exponential macro DAGs no matter how many directive lines carry them.
const MAX_MACRO_EXPANSIONS: usize = 100_000;
/// Most nested `#if`/`#ifdef` regions.
const MAX_IF_DEPTH: usize = 64;
/// Most nested parentheses in one `#if` expression.
const MAX_IF_EXPR_DEPTH: usize = 128;

/// The `#version` a source declares, if any. It must come before anything but comments.
pub fn declared_version(src: &str) -> Result<Option<u32>, String> {
    let Some(first) = first_code_line(src) else {
        return Ok(None);
    };
    let first = first.trim();
    let Some(rest) = first
        .strip_prefix('#')
        .map(str::trim_start)
        .and_then(|d| d.strip_prefix("version"))
    else {
        return Ok(None);
    };
    let mut words = rest.split_whitespace();
    match (words.next(), words.next()) {
        (Some("100"), None) => Ok(Some(100)),
        (Some("300"), Some("es")) => {
            // GLSL ES 3.00 §3.3: `#version 300 es` must appear on the very first line, with
            // only optional horizontal whitespace before `#` and no comment or newline first.
            let first_line = src.split('\n').next().unwrap_or("");
            let trimmed = first_line.trim_start_matches([' ', '\t']);
            if !trimmed.starts_with("#version") {
                return Err(
                    "line 1: #version 300 es must be on the first line with nothing before it"
                        .into(),
                );
            }
            Ok(Some(300))
        }
        _ => Err(format!(
            "line 1: unsupported #version{rest}; use '#version 300 es' or '#version 100'"
        )),
    }
}

/// Runs the preprocessor for GLSL ES `version` (100 or 300) and returns plain GLSL text.
pub fn preprocess(src: &str, version: u32) -> Result<String, String> {
    preprocess_with_extensions(src, version, ShaderExtensions::all()).map(|(text, _, _)| text)
}

/// True when a `#pragma` body is the global `STDGL invariant(all)` declaration.
pub(crate) fn is_global_invariant_pragma(rest: &str) -> bool {
    let Ok(toks) = pp_tokens(rest) else {
        return false;
    };
    toks == ["STDGL", "invariant", "(", "all", ")"]
}

/// Runs the preprocessor with the context's supported extensions and returns the text, the
/// per-line active extension timeline, and whether `#pragma STDGL invariant(all)` was active.
pub fn preprocess_with_extensions(
    src: &str,
    version: u32,
    supported: ShaderExtensions,
) -> Result<(String, ExtensionTimeline, bool), String> {
    let token_limit = if version >= 300 { 1024 } else { 256 };
    preprocess_with_token_limit(src, version, supported, token_limit)
}

/// Preprocessing entry point with the WebGL API's maximum GLSL token length.
pub(crate) fn preprocess_with_token_limit(
    src: &str,
    version: u32,
    supported: ShaderExtensions,
    token_limit: usize,
) -> Result<(String, ExtensionTimeline, bool), String> {
    let text = strip_comments(src)?;
    let mut pp = Preprocessor {
        macros: HashMap::new(),
        out: String::with_capacity(text.len()),
        emitted_tokens: 0,
        emitted_bytes: 0,
        spent_expansions: 0,
        version,
        token_limit,
        supported,
        active: ShaderExtensions::default(),
        timeline: ExtensionTimeline::default(),
        seen_tokens: false,
        seen_version: false,
        global_invariant: false,
    };
    for (name, value) in [
        ("GL_ES", 1i64),
        ("GL_FRAGMENT_PRECISION_HIGH", 1),
        ("__VERSION__", version as i64),
    ] {
        pp.macros.insert(
            name.into(),
            Macro {
                params: None,
                body: vec![value.to_string()],
            },
        );
    }
    if version < 300 {
        for (name, enabled) in [
            (
                "GL_OES_standard_derivatives",
                supported.oes_standard_derivatives,
            ),
            ("GL_EXT_frag_depth", supported.ext_frag_depth),
            (
                "GL_EXT_shader_texture_lod",
                supported.ext_shader_texture_lod,
            ),
            ("GL_EXT_draw_buffers", supported.ext_draw_buffers),
        ] {
            if enabled {
                pp.macros.insert(
                    name.into(),
                    Macro {
                        params: None,
                        body: vec!["1".into()],
                    },
                );
            }
        }
    }
    pp.run(&text)
}

struct Cond {
    /// Lines in the current branch are compiled.
    active: bool,
    /// A branch of this `#if` chain has been chosen.
    taken: bool,
    /// The enclosing region is active.
    parent: bool,
    seen_else: bool,
}

struct Macro {
    params: Option<Vec<String>>,
    body: Vec<String>,
}

struct Preprocessor {
    macros: HashMap<String, Macro>,
    out: String,
    /// Tokens emitted by every line so far, so a macro repeated across lines stays bounded.
    emitted_tokens: usize,
    /// Token bytes pushed by every line so far, so a huge identifier fails before it is stored.
    emitted_bytes: usize,
    /// Macro invocations spent by every line and `#if` expression so far.
    spent_expansions: usize,
    /// `100` or `300`: `##` pasting is rejected in ES 3.00.
    version: u32,
    /// WebGL API maximum GLSL token length: 256 in WebGL 1, 1024 in WebGL 2.
    token_limit: usize,
    /// Extensions the context supports for this compile.
    supported: ShaderExtensions,
    /// Extensions active from the `#extension` directives seen so far.
    active: ShaderExtensions,
    timeline: ExtensionTimeline,
    /// True once any non-preprocessor token line has appeared.
    seen_tokens: bool,
    /// True after the active `#version` directive has been seen.
    seen_version: bool,
    /// True after an active `#pragma STDGL invariant(all)`.
    global_invariant: bool,
}

/// Expansion counters shared across one line, so a macro DAG bomb fails cleanly.
struct ExpandStats {
    expansions: usize,
}

impl Preprocessor {
    fn run(mut self, text: &str) -> Result<(String, ExtensionTimeline, bool), String> {
        let lines: Vec<&str> = text.split('\n').collect();
        // A trailing newline produces an empty final entry that must not add another line.
        let count = if text.ends_with('\n') {
            lines.len() - 1
        } else {
            lines.len()
        };
        let mut conds: Vec<Cond> = Vec::new();
        let mut seen_code = false;
        let mut i = 0;
        while i < count {
            let start = i;
            let mut line = String::from(lines[i]);
            i += 1;
            while line.ends_with('\\') && i < lines.len() {
                line.pop();
                line.push_str(lines[i]);
                i += 1;
            }
            let consumed = i - start;
            let line_no = (start + 1) as u32;
            let at = |e: String| format!("line {line_no}: {e}");
            let active = conds.iter().all(|c| c.active);
            let trimmed = line.trim_start();
            let Some(directive) = trimmed.strip_prefix('#') else {
                if active && !trimmed.is_empty() {
                    seen_code = true;
                    self.seen_tokens = true;
                    let budget = MAX_PREPROCESSED_BYTES.saturating_sub(self.out.len() + consumed);
                    let expanded = self.expand_line(&line, budget).map_err(at)?;
                    append_checked(&mut self.out, &expanded).map_err(at)?;
                }
                for _ in 0..consumed {
                    append_checked(&mut self.out, "\n").map_err(at)?;
                }
                continue;
            };
            if active {
                validate_charset(&line).map_err(at)?;
            }
            let directive = directive.trim_start();
            let name_len = directive
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            let (name, rest) = directive.split_at(name_len);
            match name {
                "ifdef" | "ifndef" => {
                    if conds.len() >= MAX_IF_DEPTH {
                        return Err(at(format!("#if nests deeper than {MAX_IF_DEPTH}")));
                    }
                    let defined = self.macros.contains_key(rest.trim());
                    let holds = defined == (name == "ifdef");
                    conds.push(Cond {
                        active: active && holds,
                        taken: holds,
                        parent: active,
                        seen_else: false,
                    });
                }
                "if" => {
                    if conds.len() >= MAX_IF_DEPTH {
                        return Err(at(format!("#if nests deeper than {MAX_IF_DEPTH}")));
                    }
                    let holds = active && self.eval(rest).map_err(at)? != 0;
                    conds.push(Cond {
                        active: holds,
                        taken: holds,
                        parent: active,
                        seen_else: false,
                    });
                }
                "elif" => {
                    let c = conds
                        .last_mut()
                        .ok_or_else(|| at("#elif without #if".into()))?;
                    if c.seen_else {
                        return Err(at("#elif after #else".into()));
                    }
                    let (parent, taken) = (c.parent, c.taken);
                    let holds = parent && !taken && self.eval(rest).map_err(at)? != 0;
                    let c = conds
                        .last_mut()
                        .ok_or_else(|| at("#elif without #if".into()))?;
                    c.active = holds;
                    c.taken |= holds;
                }
                "else" => {
                    let c = conds
                        .last_mut()
                        .ok_or_else(|| at("#else without #if".into()))?;
                    if c.seen_else {
                        return Err(at("#else after #else".into()));
                    }
                    c.active = c.parent && !c.taken;
                    c.taken = true;
                    c.seen_else = true;
                }
                "endif" => {
                    conds.pop().ok_or_else(|| at("#endif without #if".into()))?;
                }
                _ if !active => {}
                "" if rest.trim().is_empty() => {}
                "" => {
                    return Err(at(format!("invalid preprocessor directive #{directive}")));
                }
                "version" => {
                    if seen_code {
                        return Err(at("#version must be the first line".into()));
                    }
                    if self.seen_version {
                        return Err(at("#version may only appear once".into()));
                    }
                    self.seen_version = true;
                }
                "define" => self.define(rest).map_err(at)?,
                "undef" => {
                    self.macros.remove(rest.trim());
                }
                "error" => return Err(at(format!("#error{rest}"))),
                "extension" => self.extension(rest, line_no).map_err(at)?,
                "pragma" => {
                    if is_global_invariant_pragma(rest) {
                        self.global_invariant = true;
                    }
                }
                "line" => {}
                other => return Err(at(format!("unknown directive #{other}"))),
            }
            if name != "version" && !name.is_empty() {
                seen_code = true;
            }
            for _ in 0..consumed {
                append_checked(&mut self.out, "\n").map_err(at)?;
            }
        }
        if !conds.is_empty() {
            return Err("unterminated #if".into());
        }
        Ok((self.out, self.timeline, self.global_invariant))
    }

    /// Applies one `#extension <name> : <behavior>` directive.
    fn extension(&mut self, rest: &str, line_no: u32) -> Result<(), String> {
        let toks = pp_tokens(rest)?;
        if toks.len() != 3 || toks[1] != ":" {
            return Err("#extension needs '<name> : <behavior>'".into());
        }
        let (name, behavior) = (toks[0].as_str(), toks[2].as_str());
        if !matches!(behavior, "require" | "enable" | "warn" | "disable") {
            return Err(format!(
                "unsupported #extension behavior '{behavior}'; use require, enable, warn or disable"
            ));
        }
        if behavior == "disable" && self.version < 300 && self.seen_tokens {
            return Err("#extension disable must appear before shader code".into());
        }
        if name == "all" {
            match behavior {
                "require" | "enable" => {
                    return Err(format!(
                        "#extension all : {behavior} is invalid; all allows only warn or disable"
                    ));
                }
                "disable" => self.active.disable_all(),
                _ => {}
            }
        } else if let Some(supported) = self.supported.supported(name) {
            match behavior {
                "require" => {
                    if !supported {
                        return Err(format!("extension {name} is not supported"));
                    }
                    self.active.set(name, true);
                }
                "enable" | "warn" => {
                    if supported {
                        self.active.set(name, true);
                    }
                }
                "disable" => self.active.set(name, false),
                _ => {}
            }
        } else if behavior == "require" {
            return Err(format!("extension {name} is not supported"));
        }
        self.timeline.record(line_no, self.active);
        Ok(())
    }

    fn expand_line(&mut self, line: &str, budget: usize) -> Result<String, String> {
        let toks = pp_tokens(line)?;
        let mut out = Vec::with_capacity(toks.len());
        let mut stats = ExpandStats { expansions: 0 };
        let mut emitted = self.emitted_bytes;
        self.expand(&toks, &mut out, &[], &mut stats, &mut emitted)?;
        self.emitted_bytes = emitted;
        self.spent_expansions = self.spent_expansions.saturating_add(stats.expansions);
        // Join under the remaining byte budget so one line cannot allocate past the cap.
        let mut text = String::new();
        let mut tokens = 0usize;
        let limit = self.ident_limit();
        for tok in &out {
            if is_ident(tok) && tok.len() > limit {
                return Err(format!(
                    "identifier '{tok}' is longer than {limit} characters"
                ));
            }
            match self.unsigned_literal(tok) {
                Some(digits) => {
                    for piece in ["uint", "(", digits, ")"] {
                        push_out(&mut text, &mut tokens, piece, budget)?;
                    }
                }
                None => push_out(&mut text, &mut tokens, tok, budget)?,
            }
        }
        self.emitted_tokens = self.emitted_tokens.saturating_add(tokens);
        if self.emitted_tokens > MAX_PP_TOKENS {
            return Err(format!(
                "preprocessed source exceeds {MAX_PP_TOKENS} tokens"
            ));
        }
        Ok(text)
    }

    /// Rewrites an integer literal with a `u`/`U` suffix into `uint (<digits>)`. The lexer drops
    /// the suffix, so `0u` and `0` would otherwise share one constant register and the frontend
    /// could not tell a logical right shift from an arithmetic one. ES 1.00 has no `uint`.
    fn unsigned_literal<'a>(&self, tok: &'a str) -> Option<&'a str> {
        if self.version < 300 {
            return None;
        }
        let body = tok.strip_suffix(['u', 'U'])?;
        if !body.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let digits = body
            .strip_prefix("0x")
            .or_else(|| body.strip_prefix("0X"))
            .unwrap_or(body);
        let hex = digits.len() != body.len();
        let valid = digits.bytes().all(|b| {
            if hex {
                b.is_ascii_hexdigit()
            } else {
                b.is_ascii_digit()
            }
        });
        (valid && !digits.is_empty()).then_some(body)
    }

    fn ident_limit(&self) -> usize {
        self.token_limit
    }

    fn define(&mut self, rest: &str) -> Result<(), String> {
        let rest = rest.trim_start();
        let name_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if name_len == 0 {
            return Err("#define needs a name".into());
        }
        let name_limit = self.ident_limit();
        if name_len > name_limit {
            return Err(format!("macro name is longer than {name_limit} characters"));
        }
        let (name, after) = rest.split_at(name_len);
        if name.starts_with("__") && !matches!(name, "__LINE__" | "__FILE__" | "__VERSION__") {
            return Err(format!("macro name '{name}' is reserved"));
        }
        // A '(' right after the name (no space) starts a parameter list.
        let (params, body) = match after.strip_prefix('(') {
            Some(list) => {
                let close = list.find(')').ok_or("unclosed macro parameter list")?;
                let params: Vec<String> = list[..close]
                    .split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect();
                for param in &params {
                    if param.len() > name_limit {
                        return Err(format!(
                            "macro parameter name is longer than {name_limit} characters"
                        ));
                    }
                    if param.starts_with("__")
                        && !matches!(param.as_str(), "__LINE__" | "__FILE__" | "__VERSION__")
                    {
                        return Err(format!("macro parameter '{param}' is reserved"));
                    }
                }
                (Some(params), &list[close + 1..])
            }
            None => (None, after),
        };
        let body = pp_tokens(body)?;
        for tok in &body {
            if is_ident(tok) && tok.len() > name_limit {
                return Err(format!(
                    "identifier '{tok}' is longer than {name_limit} characters"
                ));
            }
        }
        if self.version >= 300 && body.iter().any(|t| t == "##") {
            return Err("token pasting (##) is not available in GLSL ES 3.00".into());
        }
        let replacement = Macro { params, body };
        if let Some(existing) = self.macros.get(name) {
            if existing.params != replacement.params || existing.body != replacement.body {
                return Err(format!("macro '{name}' redefined"));
            }
            return Ok(());
        }
        self.macros.insert(name.to_string(), replacement);
        Ok(())
    }

    fn expand(
        &self,
        toks: &[String],
        out: &mut Vec<String>,
        hide: &[String],
        stats: &mut ExpandStats,
        emitted: &mut usize,
    ) -> Result<(), String> {
        if hide.len() >= MAX_MACRO_DEPTH {
            return Err(format!(
                "macro expansion nests deeper than {MAX_MACRO_DEPTH}"
            ));
        }
        struct StreamTok {
            tok: String,
            hide: Vec<String>,
        }
        let mut stream: Vec<StreamTok> = toks
            .iter()
            .map(|t| StreamTok {
                tok: t.clone(),
                hide: hide.to_vec(),
            })
            .collect();
        let mut i = 0;
        while i < stream.len() {
            let tok = stream[i].tok.clone();
            if !is_ident(&tok) {
                push_token(out, &tok, emitted)?;
                i += 1;
                continue;
            }
            let token_hide = stream[i].hide.clone();
            let Some(m) = self.macros.get(&tok).filter(|_| !token_hide.contains(&tok)) else {
                push_token(out, &tok, emitted)?;
                i += 1;
                continue;
            };
            let (body, next) = match &m.params {
                None => (m.body.clone(), i + 1),
                Some(params) => {
                    if stream.get(i + 1).map(|t| t.tok.as_str()) != Some("(") {
                        push_token(out, &tok, emitted)?;
                        i += 1;
                        continue;
                    }
                    let mut args: Vec<Vec<String>> = vec![Vec::new()];
                    let mut depth = 0i32;
                    let mut j = i + 2;
                    let close = loop {
                        let Some(t) = stream.get(j) else {
                            return Err(format!("macro call {tok}(...) must fit on one line"));
                        };
                        match t.tok.as_str() {
                            "(" => {
                                depth += 1;
                                args.last_mut()
                                    .ok_or_else(|| format!("macro {tok} argument missing"))?
                                    .push(t.tok.clone());
                            }
                            ")" if depth == 0 => break j,
                            ")" => {
                                depth -= 1;
                                args.last_mut()
                                    .ok_or_else(|| format!("macro {tok} argument missing"))?
                                    .push(t.tok.clone());
                            }
                            "," if depth == 0 => args.push(Vec::new()),
                            other => args
                                .last_mut()
                                .ok_or_else(|| format!("macro {tok} argument missing"))?
                                .push(other.to_string()),
                        }
                        j += 1;
                    };
                    let empty_call = params.is_empty() && args.len() == 1 && args[0].is_empty();
                    if args.len() != params.len() && !empty_call {
                        return Err(format!(
                            "macro {tok} takes {} argument(s), found {}",
                            params.len(),
                            args.len()
                        ));
                    }
                    // Arguments expand before substitution with this macro still visible, so a
                    // nested call to the same macro (`MAX(MAX(a, b), c)`) expands normally.
                    let mut expanded = Vec::with_capacity(args.len());
                    for arg in &args {
                        let mut e = Vec::new();
                        self.expand(arg, &mut e, &token_hide, stats, emitted)?;
                        expanded.push(e);
                    }
                    (substitute(&m.body, params, &expanded), close + 1)
                }
            };
            stats.expansions += 1;
            if stats.expansions > MAX_MACRO_EXPANSIONS {
                return Err(format!(
                    "more than {MAX_MACRO_EXPANSIONS} macro expansions on one line"
                ));
            }
            let mut next_hide = token_hide;
            next_hide.push(tok);
            if next_hide.len() >= MAX_MACRO_DEPTH {
                return Err(format!(
                    "macro expansion nests deeper than {MAX_MACRO_DEPTH}"
                ));
            }
            let replacement: Vec<StreamTok> = body
                .into_iter()
                .map(|t| StreamTok {
                    tok: t,
                    hide: next_hide.clone(),
                })
                .collect();
            stream.splice(i..next, replacement);
            // Rescan the replacement together with the remaining tokens so a function-like
            // macro invocation split across an expansion boundary still finds its `)`.
        }
        Ok(())
    }

    /// Evaluates an `#if` expression over integers; unknown identifiers are 0. The expansion it
    /// spends is charged to the same global byte and expansion budgets as a code line, so a
    /// source full of `#if` bombs cannot reset the budget on every directive.
    fn eval(&mut self, expr: &str) -> Result<i64, String> {
        let toks = pp_tokens(expr)?;
        let mut resolved = Vec::with_capacity(toks.len());
        let mut i = 0;
        while i < toks.len() {
            if toks[i] == "defined" {
                let paren = toks.get(i + 1).map(String::as_str) == Some("(");
                let name_at = i + 1 + usize::from(paren);
                let Some(name) = toks.get(name_at) else {
                    return Err("'defined' needs a macro name".into());
                };
                resolved.push(i64::from(self.macros.contains_key(name)).to_string());
                i = name_at + 1 + usize::from(paren);
            } else {
                resolved.push(toks[i].clone());
                i += 1;
            }
        }
        let mut expanded = Vec::new();
        let mut stats = ExpandStats { expansions: 0 };
        let mut emitted = self.emitted_bytes;
        self.expand(&resolved, &mut expanded, &[], &mut stats, &mut emitted)?;
        self.emitted_bytes = emitted;
        self.spent_expansions = self.spent_expansions.saturating_add(stats.expansions);
        if self.spent_expansions > MAX_MACRO_EXPANSIONS {
            return Err(format!(
                "more than {MAX_MACRO_EXPANSIONS} macro expansions in one source"
            ));
        }
        let text = expanded.join(" ");
        let mut tokens = Tokens::default();
        lex_into(&text, 1, &mut tokens)
            .map_err(|e| e.trim_start_matches("line 1: ").to_string())?;
        let mut e = IfExpr {
            toks: &tokens.toks,
            pos: 0,
            depth: 0,
        };
        let v = e.binary(0)?;
        if e.pos != e.toks.len() {
            return Err("unexpected tokens in #if".into());
        }
        Ok(v)
    }
}

/// Replaces parameters in a macro body, merging `##` neighbours into one token. An empty
/// argument next to `##` is a placemarker: the paste yields the other token and glues nothing.
fn substitute(body: &[String], params: &[String], args: &[Vec<String>]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(body.len());
    let mut glue = false;
    // True when the last emitted token belongs to the body element just before a `##`; an
    // empty argument leaves a placemarker, so `foo a ## b` with `a` empty is `foo y`.
    let mut glueable = false;
    for tok in body {
        if tok == "##" {
            glue = true;
            continue;
        }
        let piece: Vec<String> = match params.iter().position(|p| p == tok) {
            Some(k) => args.get(k).cloned().unwrap_or_default(),
            None => vec![tok.clone()],
        };
        if piece.is_empty() {
            glueable = false;
            glue = false;
            continue;
        }
        if glue {
            if glueable {
                if let Some(last) = out.pop() {
                    out.push(format!("{last}{}", piece[0]));
                } else {
                    out.push(piece[0].clone());
                }
            } else {
                out.push(piece[0].clone());
            }
            out.extend(piece[1..].iter().cloned());
            glue = false;
        } else {
            out.extend(piece);
        }
        glueable = true;
    }
    out
}

/// Appends one expanded token, failing once the token or byte budget is spent. The byte count
/// grows before the token is stored, so a huge identifier fails instead of being retained.
fn push_token(out: &mut Vec<String>, tok: &str, emitted: &mut usize) -> Result<(), String> {
    *emitted = emitted.saturating_add(tok.len() + 1);
    if *emitted > MAX_PREPROCESSED_BYTES {
        return Err(format!(
            "preprocessed source exceeds {MAX_PREPROCESSED_BYTES} bytes"
        ));
    }
    if out.len() >= MAX_PP_TOKENS {
        return Err(format!(
            "preprocessed source exceeds {MAX_PP_TOKENS} tokens"
        ));
    }
    out.push(tok.to_string());
    Ok(())
}

/// Appends `text`, failing before the global preprocessed byte cap is exceeded.
fn append_checked(out: &mut String, text: &str) -> Result<(), String> {
    if out.len() + text.len() > MAX_PREPROCESSED_BYTES {
        return Err(format!(
            "preprocessed source exceeds {MAX_PREPROCESSED_BYTES} bytes"
        ));
    }
    out.push_str(text);
    Ok(())
}

/// Appends one expanded token, charging the token count and the line's remaining byte budget.
fn push_out(
    text: &mut String,
    tokens: &mut usize,
    piece: &str,
    budget: usize,
) -> Result<(), String> {
    let extra = piece.len() + usize::from(*tokens > 0);
    if text.len() + extra > budget {
        return Err(format!(
            "preprocessed source exceeds {MAX_PREPROCESSED_BYTES} bytes"
        ));
    }
    if *tokens > 0 {
        text.push(' ');
    }
    text.push_str(piece);
    *tokens += 1;
    Ok(())
}

fn is_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Rejects characters outside the GLSL source character set.
pub(crate) fn validate_charset(text: &str) -> Result<(), String> {
    for b in text.bytes() {
        let ok = b.is_ascii_alphanumeric()
            || b.is_ascii_whitespace()
            || matches!(
                b,
                b'_' | b'.'
                    | b'+'
                    | b'-'
                    | b'/'
                    | b'*'
                    | b'%'
                    | b'<'
                    | b'>'
                    | b'['
                    | b']'
                    | b'('
                    | b')'
                    | b'{'
                    | b'}'
                    | b'^'
                    | b'|'
                    | b'&'
                    | b'~'
                    | b'='
                    | b'!'
                    | b':'
                    | b';'
                    | b','
                    | b'?'
                    | b'#'
                    | b'\\'
            );
        if !ok {
            return Err(format!(
                "invalid character '{}' in shader source",
                char::from(b)
            ));
        }
    }
    Ok(())
}

/// Splits a line into preprocessor tokens; whitespace is dropped and re-inserted on output.
fn pp_tokens(text: &str) -> Result<Vec<String>, String> {
    validate_charset(text)?;
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(text[start..i].to_string());
            continue;
        }
        if b.is_ascii_digit() || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                let number_char = c.is_ascii_alphanumeric() || c == b'.';
                let exponent_sign = (c == b'+' || c == b'-')
                    && matches!(bytes[i - 1], b'e' | b'E' | b'p' | b'P')
                    && (bytes[start].is_ascii_digit() || bytes[start] == b'.');
                if !number_char && !exponent_sign {
                    break;
                }
                i += 1;
            }
            out.push(text[start..i].to_string());
            continue;
        }
        let rest = &text[i..];
        let op = [
            "<<=", ">>=", "##", "&&", "||", "^^", "==", "!=", "<=", ">=", "<<", ">>", "+=", "-=",
            "*=", "/=", "%=", "&=", "|=", "^=", "++", "--",
        ]
        .iter()
        .find(|op| rest.starts_with(*op));
        if let Some(op) = op {
            out.push((*op).to_string());
            i += op.len();
            continue;
        }
        let ch = text[i..].chars().next().ok_or("unexpected end of line")?;
        out.push(ch.to_string());
        i += ch.len_utf8();
    }
    Ok(out)
}

/// First line with non-whitespace outside comments, without copying the whole source.
fn first_code_line(src: &str) -> Option<String> {
    let b = src.as_bytes();
    let mut line: Vec<u8> = Vec::new();
    let mut block = false;
    let mut i = 0;
    while i <= b.len() {
        let at_end = i == b.len();
        if !at_end && block {
            if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                block = false;
                i += 2;
                continue;
            }
            if b[i] == b'\n' {
                if line.iter().any(|c| !c.is_ascii_whitespace()) {
                    return Some(String::from_utf8(line).unwrap_or_default());
                }
                line.clear();
            }
            i += 1;
            continue;
        }
        if !at_end && b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !at_end && b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            block = true;
            i += 2;
            continue;
        }
        if at_end || b[i] == b'\n' {
            if line.iter().any(|c| !c.is_ascii_whitespace()) {
                return Some(String::from_utf8(line).unwrap_or_default());
            }
            line.clear();
            if at_end {
                return None;
            }
            i += 1;
            continue;
        }
        line.push(b[i]);
        i += 1;
    }
    None
}

/// Replaces comments with spaces, keeping newlines so line numbers stay put.
fn strip_comments(src: &str) -> Result<String, String> {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let mut line = 1u32;
    while i < b.len() {
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < b.len() {
                if b[i] == b'\n' {
                    break;
                }
                // A backslash immediately before a newline continues the line comment, so the
                // next line stays part of the comment; keep the newline for line numbers.
                if b[i] == b'\\' {
                    if b.get(i + 1) == Some(&b'\n') {
                        out.push(b'\n');
                        line += 1;
                        i += 2;
                        continue;
                    }
                    if b.get(i + 1) == Some(&b'\r') && b.get(i + 2) == Some(&b'\n') {
                        out.push(b'\n');
                        line += 1;
                        i += 3;
                        continue;
                    }
                }
                i += 1;
            }
        } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            let start_line = line;
            i += 2;
            let mut closed = false;
            while i < b.len() {
                if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    closed = true;
                    i += 2;
                    break;
                }
                if b[i] == b'\n' {
                    line += 1;
                }
                out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
            if !closed {
                return Err(format!("line {start_line}: unterminated block comment"));
            }
            out.push(b' ');
            // A comment separates adjacent tokens.
            continue;
        } else {
            if b[i] == b'\n' {
                line += 1;
            }
            out.push(b[i]);
            i += 1;
        }
    }
    Ok(String::from_utf8(out).unwrap_or_default())
}

/// Precedence climbing over `#if` integer expressions.
struct IfExpr<'a> {
    toks: &'a [Tok],
    pos: usize,
    /// Parenthesis nesting, capped so a pathological expression fails instead of overflowing.
    depth: usize,
}

impl IfExpr<'_> {
    fn binary(&mut self, min_prec: u8) -> Result<i64, String> {
        let mut lhs = self.unary()?;
        loop {
            let Some(tok) = self.toks.get(self.pos) else {
                return Ok(lhs);
            };
            let prec = match tok {
                Tok::OrOr => 1,
                Tok::AndAnd => 2,
                Tok::Pipe => 3,
                Tok::Caret => 4,
                Tok::Amp => 5,
                Tok::EqEq | Tok::NotEq => 6,
                Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge => 7,
                Tok::Shl | Tok::Shr => 8,
                Tok::Plus | Tok::Minus => 9,
                Tok::Star | Tok::Slash | Tok::Percent => 10,
                _ => return Ok(lhs),
            };
            if prec < min_prec {
                return Ok(lhs);
            }
            let tok = tok.clone();
            self.pos += 1;
            let rhs = self.binary(prec + 1)?;
            lhs = match tok {
                Tok::OrOr => i64::from(lhs != 0 || rhs != 0),
                Tok::AndAnd => i64::from(lhs != 0 && rhs != 0),
                Tok::Pipe => lhs | rhs,
                Tok::Caret => lhs ^ rhs,
                Tok::Amp => lhs & rhs,
                Tok::EqEq => i64::from(lhs == rhs),
                Tok::NotEq => i64::from(lhs != rhs),
                Tok::Lt => i64::from(lhs < rhs),
                Tok::Le => i64::from(lhs <= rhs),
                Tok::Gt => i64::from(lhs > rhs),
                Tok::Ge => i64::from(lhs >= rhs),
                Tok::Shl => lhs.wrapping_shl(rhs as u32),
                Tok::Shr => lhs.wrapping_shr(rhs as u32),
                Tok::Plus => lhs.wrapping_add(rhs),
                Tok::Minus => lhs.wrapping_sub(rhs),
                Tok::Star => lhs.wrapping_mul(rhs),
                Tok::Slash | Tok::Percent if rhs == 0 => {
                    return Err("division by zero in #if".into())
                }
                Tok::Slash => lhs.wrapping_div(rhs),
                _ => lhs.wrapping_rem(rhs),
            };
        }
    }

    fn unary(&mut self) -> Result<i64, String> {
        let tok = self
            .toks
            .get(self.pos)
            .cloned()
            .ok_or("incomplete #if expression")?;
        self.pos += 1;
        match tok {
            Tok::Int(v) => Ok(v),
            Tok::Float(v) => Ok(v as i64),
            Tok::Ident(name) => Err(format!("undefined identifier '{name}' in #if")),
            Tok::Bang => Ok(i64::from(self.unary()? == 0)),
            Tok::Minus => Ok(self.unary()?.wrapping_neg()),
            Tok::Plus => self.unary(),
            Tok::Tilde => Ok(!self.unary()?),
            Tok::LParen => {
                if self.depth >= MAX_IF_EXPR_DEPTH {
                    return Err("parentheses nest too deeply in #if".into());
                }
                self.depth += 1;
                let v = self.binary(0);
                self.depth -= 1;
                let v = v?;
                if self.toks.get(self.pos) != Some(&Tok::RParen) {
                    return Err("expected ')' in #if".into());
                }
                self.pos += 1;
                Ok(v)
            }
            other => Err(format!("unexpected {other:?} in #if")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_and_function_macros_expand() {
        let src = "#define N 4\n#define SQ(x) ((x) * (x))\nfloat a = SQ(N);\n";
        let out = preprocess(src, 100).expect("preprocess");
        assert!(out.contains("( ( 4 ) * ( 4 ) )"), "{out}");
    }

    #[test]
    fn member_access_is_not_glued_to_identifiers() {
        let src = "#define gl_FragColor pc_fragColor\ngl_FragColor.rgb = vec3(1.0);\ngl_FragColor.a *= .5;\n";
        let out = preprocess(src, 100).expect("preprocess");
        assert!(out.contains("pc_fragColor . rgb = vec3 ( 1.0 ) ;"), "{out}");
        assert!(out.contains("pc_fragColor . a *= .5 ;"), "{out}");

        let toks = pp_tokens("a = 256.0 + .5 + 1e-3 + 256. * 256.;").expect("tokens");
        assert_eq!(
            toks,
            ["a", "=", "256.0", "+", ".5", "+", "1e-3", "+", "256.", "*", "256.", ";"]
        );

        let lexed = crate::shader::lex::lex("pc_fragColor . rgb").expect("lex");
        assert_eq!(
            lexed.toks,
            [
                Tok::Ident("pc_fragColor".into()),
                Tok::Dot,
                Tok::Ident("rgb".into()),
                Tok::Eof
            ]
        );
    }

    #[test]
    fn conditionals_and_paste() {
        let src = "#define A 1\n#if defined(A) && A == 1\n#define CAT(a, b) a ## b\nint CAT(foo, bar);\n#else\nbroken;\n#endif\n";
        let out = preprocess(src, 100).expect("preprocess");
        assert!(out.contains("int foobar ;"), "{out}");
        assert!(!out.contains("broken"), "{out}");
    }

    #[test]
    fn comments_keep_line_count() {
        let src = "a;\n/* x\ny */\nb;\n// z\nc;\n";
        let out = preprocess(src, 100).expect("preprocess");
        assert_eq!(out.matches('\n').count(), src.matches('\n').count());
        assert_eq!(
            declared_version("#version 300 es\nvoid main(){}"),
            Ok(Some(300))
        );
        assert_eq!(declared_version("// hi\nvoid main(){}"), Ok(None));
    }

    #[test]
    fn bad_version_and_error_directive() {
        assert!(declared_version("#version 310 es\n").is_err());
        assert!(preprocess("#error nope\n", 100).is_err());
    }

    #[test]
    fn nested_same_name_macro_expands_arguments_first() {
        let src = "#define MAX(a, b) ((a) > (b) ? (a) : (b))\nint x = MAX(MAX(1, 2), 3);\n";
        let out = preprocess(src, 100).expect("preprocess");
        assert!(!out.contains("MAX"), "{out}");
        assert!(out.contains("3"), "{out}");
    }

    #[test]
    fn macro_dag_bomb_and_deep_chains_fail_cleanly() {
        let mut bomb = String::from("#define M0 x\n");
        for i in 1..=18 {
            bomb.push_str(&format!("#define M{i} M{} M{}\n", i - 1, i - 1));
        }
        bomb.push_str("M18;\n");
        let e = preprocess(&bomb, 100).expect_err("a doubling macro DAG is bounded");
        assert!(e.contains("token") || e.contains("expansion"), "{e}");

        let mut chain = String::from("#define C0 x\n");
        for i in 1..=40 {
            chain.push_str(&format!("#define C{i} C{}\n", i - 1));
        }
        chain.push_str("C40;\n");
        let e = preprocess(&chain, 100).expect_err("a deep macro chain is bounded");
        assert!(e.contains("deep") || e.contains("nests"), "{e}");
    }

    #[test]
    fn es3_rejects_token_pasting_and_es1_handles_empty_arguments() {
        let es3 = "#version 300 es\n#define CAT(a, b) a ## b\nint CAT(x, y);\n";
        let e = preprocess(es3, 300).expect_err("## is not in ES 3.00");
        assert!(e.contains("##"), "{e}");

        let src = "#define P(a, b) foo a ## b bar\nint P(x, );\nint P(, y);\n";
        let out = preprocess(src, 100).expect("preprocess");
        assert!(out.contains("foo x bar"), "{out}");
        assert!(out.contains("foo y bar"), "{out}");
    }

    #[test]
    fn if_nesting_is_capped() {
        let mut src = String::new();
        for _ in 0..=MAX_IF_DEPTH {
            src.push_str("#if 1\n");
        }
        for _ in 0..=MAX_IF_DEPTH {
            src.push_str("#endif\n");
        }
        let e = preprocess(&src, 100).expect_err("#if nests too deep");
        assert!(e.contains("nests"), "{e}");
    }

    #[test]
    fn multiline_macro_bomb_fails_cleanly_with_bounded_output() {
        // security-reviewer repro: a 512-token macro body repeated on 2,000 lines.
        let body = vec!["x"; 512].join(" ");
        let mut src = format!("#define A {body}\n");
        for _ in 0..2_000 {
            src.push_str("A;\n");
        }
        let started = std::time::Instant::now();
        let e = preprocess(&src, 100).expect_err("the token budget must be global");
        assert!(e.contains("token") || e.contains("bytes"), "{e}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "must fail fast"
        );

        // Per-line tokens stay under the budget, but the joined text passes the byte cap.
        let word = "y".repeat(32);
        let body = vec![word.as_str(); 100].join(" ");
        let mut src = format!("#define B {body}\n");
        for _ in 0..2_000 {
            src.push_str("B;\n");
        }
        let e = preprocess(&src, 100).expect_err("the byte budget must bound the output");
        assert!(e.contains("bytes"), "{e}");
    }

    #[test]
    fn huge_identifiers_fail_before_they_are_retained() {
        // security-reviewer repro: a 4 KB identifier repeated on one line would otherwise be
        // pushed into `Vec<String>` 100k times (~400 MB) before the joined text is checked.
        let word = "z".repeat(4096);
        let mut src = format!("#define BIG {word}\n");
        for _ in 0..100_000 {
            src.push_str("BIG ");
        }
        src.push_str(";\n");
        let started = std::time::Instant::now();
        let e = preprocess(&src, 100).expect_err("the per-token cap must bound the Vec");
        assert!(e.contains("bytes") || e.contains("longer than"), "{e}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "must fail fast"
        );
    }

    #[test]
    fn if_expression_expansion_is_byte_bounded() {
        // `eval` expands `#if` operands into its own `Vec<String>`, so it needs the same cap.
        let word = "z".repeat(4096);
        let mut src = format!("#define BIG {word}\n#if ");
        for _ in 0..100_000 {
            src.push_str("BIG ");
        }
        src.push_str("\n#endif\n");
        let e = preprocess(&src, 100).expect_err("the #if expansion is byte bounded");
        assert!(e.contains("bytes") || e.contains("longer than"), "{e}");
    }

    #[test]
    fn if_expression_bombs_cannot_reset_the_expansion_budget_per_line() {
        // security-reviewer repro: `M16` is 65_535 expansions / 131_071 tokens, under every
        // per-call cap, so 16 source bytes per `#if` bought a fresh 100_000-expansion budget.
        let mut src = String::from("#define M0 x\n");
        for i in 1..=16 {
            src.push_str(&format!("#define M{i} M{} + M{}\n", i - 1, i - 1));
        }
        while src.len() + 16 < 1_000_000 {
            src.push_str("#if M16\n#endif\n");
        }
        let started = std::time::Instant::now();
        let e = preprocess(&src, 100).expect_err("the expansion budget must be global");
        assert!(
            e.contains("expansion") || e.contains("bytes") || e.contains("token"),
            "{e}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn unsigned_integer_literals_keep_their_type() {
        // The lexer drops the `u` suffix, so `0u` and `0` would share one constant register.
        let out = preprocess("uint p = 0xBC000000u;\n", 300).expect("preprocess");
        assert!(out.contains("uint ( 0xBC000000 )"), "{out}");
        let out = preprocess("uint z = 0u;\nint n = 0;\n", 300).expect("preprocess");
        assert!(out.contains("uint ( 0 )"), "{out}");
        assert!(
            out.contains("int n = 0 ;"),
            "a plain literal is untouched: {out}"
        );
        // GLSL ES 1.00 has no `uint`, so the suffix keeps its old lenient treatment.
        let out = preprocess("float z = 0u;\n", 100).expect("preprocess");
        assert!(out.contains("0u"), "{out}");
        // `#if` expressions are evaluated before the rewrite, so a suffixed operand still works.
        let out = preprocess("#if 1u\nint x;\n#endif\n", 300).expect("preprocess");
        assert!(out.contains("int x ;"), "{out}");
        // A float literal is not an integer literal, and an identifier is left alone.
        let out = preprocess("float f = 1.0;\nint v = value;\n", 300).expect("preprocess");
        assert!(out.contains("1.0"), "{out}");
        assert!(out.contains("value"), "{out}");
    }
}

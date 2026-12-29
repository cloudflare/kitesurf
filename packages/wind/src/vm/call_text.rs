// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Names a callee or another expression in an error from the source text, as V8 prints it.

use alloc::borrow::ToOwned;
use alloc::string::String;

use crate::atom::AtomTable;
use crate::builtins::describe::{call_site_text, function_name, value_text};
use crate::builtins::number_ops::{INT_DIGITS, int_digits, number_to_string};
use crate::compiler::bytecode::{ConstArray, SourceText};
use crate::compiler::expr::unwrap_paren;
use crate::error::{ErrorKind, JsError, Span, error_parts, error_wrap};
use crate::parser::ast::{
    ArrayElem, AstArena, BinaryOp, ExprId, ExprKind, LogicalOp, MemberProp, Range, TemplatePart,
    UnaryOp, UpdateOp,
};
use crate::parser::parse_site_text;
use crate::value::{ChunkId, ObjectId, Value};

use super::Vm;

/// A longer expression is not worth parsing for a message.
const MAX_SITE_BYTES: usize = 1024;
const UNNAMED: &str = "(intermediate value)";

/// The error for calling `callee` with the instruction at `instr_pc`.
pub(super) fn not_a_function(vm: &mut Vm, instr_pc: u32, callee: Value) -> JsError {
    let text = callee_text(vm, instr_pc, false).unwrap_or_else(|| call_site_text(vm, callee));
    error_parts(ErrorKind::TypeError, &[text.as_str(), " is not a function"])
}

/// The error for `new` with a `callee` that is not a constructor.
pub(super) fn not_a_constructor(vm: &mut Vm, instr_pc: u32, callee: Value) -> JsError {
    let text = callee_text(vm, instr_pc, true).unwrap_or_else(|| call_site_text(vm, callee));
    error_parts(
        ErrorKind::TypeError,
        &[text.as_str(), " is not a constructor"],
    )
}

/// The error for a `callee` that native code calls, which has no text in the script.
pub(super) fn value_not_a_function(vm: &Vm, callee: Value) -> JsError {
    let text = call_site_text(vm, callee);
    error_parts(ErrorKind::TypeError, &[text.as_str(), " is not a function"])
}

/// The error for a `callee` that native code constructs, which has no text in the script.
pub(crate) fn not_constructible(vm: &Vm, callee: Value) -> JsError {
    let text = value_text(vm, callee);
    error_parts(
        ErrorKind::TypeError,
        &[text.as_str(), " is not a constructor"],
    )
}

/// The error for calling the class `callee`, whose constructor is `chunk`.
pub(super) fn class_without_new(vm: &Vm, callee: ObjectId, chunk: ChunkId) -> JsError {
    let written = vm
        .atoms
        .resolve(vm.chunk_name(chunk))
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let name = written
        .or_else(|| function_name(vm, Value::from_object(callee)))
        .unwrap_or_default();
    if name.is_empty() {
        return error_wrap(
            ErrorKind::TypeError,
            "Class ",
            "constructors",
            " cannot be invoked without 'new'",
        );
    }
    error_parts(
        ErrorKind::TypeError,
        &[
            "Class constructor ",
            name.as_str(),
            " cannot be invoked without 'new'",
        ],
    )
}

/// The parsed source text of an instruction.
pub(super) struct Site<'a> {
    pub(super) arena: &'a AstArena,
    pub(super) atoms: &'a AtomTable,
    pub(super) text: &'a str,
    pub(super) expr: ExprId,
}

/// Runs `body` on the expression at `instr_pc`. Code that the engine adds, such as the calls of
/// an iterator, has an empty span and no text.
pub(super) fn with_site<T>(
    vm: &mut Vm,
    instr_pc: u32,
    body: impl FnOnce(Site<'_>) -> T,
) -> Option<T> {
    let (source, span) = site_source(vm, instr_pc)?;
    let text = source.get(span.start as usize..span.end as usize)?;
    if text.is_empty() || text.len() > MAX_SITE_BYTES {
        return None;
    }
    let (arena, expr) = parse_site_text(text, &mut vm.atoms)?;
    Some(body(Site {
        arena: &arena,
        atoms: &vm.atoms,
        text,
        expr,
    }))
}

fn site_source(vm: &mut Vm, instr_pc: u32) -> Option<(SourceText, Span)> {
    let chunk_id = vm.frames.last()?.chunk();
    let span = vm.chunk_body(chunk_id).ok()?.span_at(instr_pc as usize)?;
    let source = vm.chunk_script_source(chunk_id)?;
    Some((source, span))
}

/// Whether the script holds the text of the instruction, even when it is not an expression.
pub(super) fn site_has_text(vm: &mut Vm, instr_pc: u32) -> bool {
    site_source(vm, instr_pc).is_some_and(|(_, span)| span.end > span.start)
}

/// The expression at `instr_pc` as V8 prints it. A parameter or a loop variable has the text of
/// its pattern there, which `is_pattern` finds, and not the text of a value.
pub(super) fn site_text(
    vm: &mut Vm,
    instr_pc: u32,
    is_pattern: fn(&ExprKind) -> bool,
) -> Option<String> {
    with_site(vm, instr_pc, |site| {
        let found = is_pattern(&site.arena.expr(site.expr).kind);
        (!found).then(|| site.print(site.expr))
    })?
}

fn callee_text(vm: &mut Vm, instr_pc: u32, construct: bool) -> Option<String> {
    let (_, span) = site_source(vm, instr_pc)?;
    if (span.end - span.start) as usize > MAX_SITE_BYTES {
        return Some(UNNAMED.to_owned());
    }
    with_site(vm, instr_pc, |site| match site.arena.expr(site.expr).kind {
        ExprKind::New { callee, .. } if construct => Some(site.print(callee)),
        _ if construct => None,
        _ => Some(site.print(site.expr)),
    })?
}

impl Site<'_> {
    fn print(&self, expr: ExprId) -> String {
        let mut printer = Printer {
            arena: self.arena,
            atoms: self.atoms,
            text: self.text,
            out: String::new(),
        };
        printer.print(expr);
        printer.out
    }
}

struct Printer<'a> {
    arena: &'a AstArena,
    atoms: &'a AtomTable,
    text: &'a str,
    out: String,
}

impl Printer<'_> {
    fn atom(&mut self, atom: crate::atom::Atom) {
        self.out.push_str(self.atoms.resolve(atom).unwrap_or(""));
    }

    /// The parser bounds the depth, so this can recurse.
    fn print(&mut self, expr: ExprId) {
        let expr = unwrap_paren(self.arena, expr);
        match self.arena.expr(expr).kind {
            ExprKind::Identifier(name) => self.atom(name),
            ExprKind::This => self.out.push_str("this"),
            ExprKind::Null => self.out.push_str("null"),
            ExprKind::Boolean(value) => self.out.push_str(if value { "true" } else { "false" }),
            ExprKind::Number(value) => {
                self.out.push_str(&number_to_string(value, 10));
            }
            ExprKind::String(text) => {
                self.out.push('"');
                self.out.push_str(&self.arena.strings.to_lossy_string(text));
                self.out.push('"');
            }
            ExprKind::Array { elems } => {
                self.out.push('[');
                for (index, elem) in self.arena.array_elems(elems).iter().enumerate() {
                    if index > 0 {
                        self.out.push(',');
                    }
                    if let ArrayElem::Expr(item) = *elem {
                        self.print(item);
                    }
                }
                self.out.push(']');
            }
            ExprKind::Member {
                object,
                property,
                optional,
            } => self.member(object, property, optional),
            ExprKind::Call { callee, .. } => {
                self.print(callee);
                self.out.push_str("(...)");
            }
            ExprKind::RegExp { .. } => {
                let span = self.arena.expr(expr).span;
                let text = self.text.get(span.start as usize..span.end as usize);
                self.out.push_str(text.unwrap_or(UNNAMED));
            }
            ExprKind::ConstArray(index) => self.const_array(index),
            ExprKind::Object { props } => {
                self.out.push('{');
                for _ in 0..props.len {
                    self.out.push_str(UNNAMED);
                }
                self.out.push('}');
            }
            ExprKind::Template { parts } => self.template(parts),
            ExprKind::Assign { target, .. } => self.print(target),
            ExprKind::Spread { arg } => {
                self.out.push_str("...");
                self.print(arg);
            }
            ExprKind::Unary {
                op: UnaryOp::Minus,
                arg,
            } if matches!(self.arena.expr(arg).kind, ExprKind::Number(_)) => {
                self.out.push('-');
                self.print(arg);
            }
            ExprKind::Update { op, prefix, arg } => {
                let sign = if op == UpdateOp::Increment {
                    "++"
                } else {
                    "--"
                };
                self.out.push('(');
                self.out.push_str(if prefix { sign } else { "" });
                self.print(arg);
                self.out.push_str(if prefix { "" } else { sign });
                self.out.push(')');
            }
            ExprKind::Unary { op, arg } => {
                self.out.push('(');
                self.out.push_str(unary_text(op));
                self.print(arg);
                self.out.push(')');
            }
            ExprKind::Binary { op, left, right } => self.pair(left, binary_text(op), right),
            ExprKind::Logical { op, left, right } => {
                let text = match op {
                    LogicalOp::And => " && ",
                    LogicalOp::Or => " || ",
                    LogicalOp::Nullish => " ?? ",
                };
                self.pair(left, text, right);
            }
            ExprKind::Sequence { items } => {
                self.out.push('(');
                for (index, &item) in self.arena.expr_items(items).iter().enumerate() {
                    if index > 0 {
                        self.out.push_str(" , ");
                    }
                    self.print(item);
                }
                self.out.push(')');
            }
            // V8 prints the three operands of a conditional without their text.
            ExprKind::Conditional { .. } => {
                for _ in 0..3 {
                    self.out.push_str(UNNAMED);
                }
            }
            _ => self.out.push_str(UNNAMED),
        }
    }

    fn const_array(&mut self, index: u32) {
        self.out.push('[');
        match &self.arena.const_arrays[index as usize] {
            ConstArray::I32(items) => {
                let mut buffer = [0u8; INT_DIGITS];
                for (i, &value) in items.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    let text = int_digits(value, 10, &mut buffer);
                    self.out.push_str(&String::from_utf8_lossy(text));
                }
            }
            ConstArray::F64(items) => {
                for (i, &value) in items.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    self.out.push_str(&number_to_string(value, 10));
                }
            }
            ConstArray::Values(_) => self.out.push_str(UNNAMED),
        }
        self.out.push(']');
    }

    fn pair(&mut self, left: ExprId, op: &str, right: ExprId) {
        self.out.push('(');
        self.print(left);
        self.out.push_str(op);
        self.print(right);
        self.out.push(')');
    }

    /// V8 leaves out the fixed text of a template that has values.
    fn template(&mut self, parts: Range) {
        let parts = self.arena.template_parts(parts);
        if let [TemplatePart::Quasi(quasi)] = parts {
            let text = quasi.cooked.unwrap_or(quasi.raw);
            self.out.push('"');
            self.out.push_str(&self.arena.strings.to_lossy_string(text));
            return self.out.push('"');
        }
        for part in parts {
            if let TemplatePart::Expr(value) = part {
                self.print(*value);
            }
        }
    }

    fn member(&mut self, object: ExprId, property: MemberProp, optional: bool) {
        self.print(object);
        let key = match property {
            MemberProp::Ident(name) => {
                self.out.push_str(if optional { "?." } else { "." });
                return self.atom(name);
            }
            MemberProp::Private(name) => {
                self.out.push_str(if optional { "?.[#" } else { "[#" });
                let name = self.atoms.resolve(name).unwrap_or("");
                self.out.push_str(name.trim_start_matches('#'));
                return self.out.push(']');
            }
            MemberProp::Expr(key) => key,
        };
        if let ExprKind::String(text) = self.arena.expr(key).kind {
            self.out.push_str(if optional { "?." } else { "." });
            self.out.push_str(&self.arena.strings.to_lossy_string(text));
            return;
        }
        self.out.push_str(if optional { "?.[" } else { "[" });
        self.print(key);
        self.out.push(']');
    }
}

const fn unary_text(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Delete => "delete ",
        UnaryOp::Void => "void ",
        UnaryOp::Typeof => "typeof ",
        UnaryOp::Plus => "+",
        UnaryOp::Minus => "-",
        UnaryOp::BitNot => "~",
        UnaryOp::Not => "!",
    }
}

const fn binary_text(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => " + ",
        BinaryOp::Sub => " - ",
        BinaryOp::Mul => " * ",
        BinaryOp::Div => " / ",
        BinaryOp::Mod => " % ",
        BinaryOp::Exp => " ** ",
        BinaryOp::Shl => " << ",
        BinaryOp::Shr => " >> ",
        BinaryOp::Ushr => " >>> ",
        BinaryOp::BitAnd => " & ",
        BinaryOp::BitOr => " | ",
        BinaryOp::BitXor => " ^ ",
        BinaryOp::Eq => " == ",
        BinaryOp::Neq => " != ",
        BinaryOp::StrictEq => " === ",
        BinaryOp::StrictNeq => " !== ",
        BinaryOp::Lt => " < ",
        BinaryOp::Le => " <= ",
        BinaryOp::Gt => " > ",
        BinaryOp::Ge => " >= ",
        BinaryOp::In => " in ",
        BinaryOp::Instanceof => " instanceof ",
    }
}

#[cfg(test)]
mod tests;

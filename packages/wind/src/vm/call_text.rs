// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Names the callee in "is not a function" from the source text, in the words that V8 uses.

use crate::atom::AtomTable;
use crate::builtins::number_ops::number_to_string;
use crate::compiler::expr::unwrap_paren;
use crate::error::{ErrorKind, JsError};
use crate::parser::ast::{
    ArrayElem, AstArena, BinaryOp, ExprId, ExprKind, LogicalOp, MemberProp, Range, TemplatePart,
    UnaryOp, UpdateOp,
};
use crate::parser::parse_callee_text;
use crate::value::{ChunkId, Value};

use super::Vm;

/// A longer callee is not worth parsing for a message.
const MAX_CALLEE_BYTES: usize = 1024;
const UNNAMED: &str = "(intermediate value)";

/// The error for calling `callee` with the instruction at `instr_pc`.
pub(super) fn not_a_function(vm: &mut Vm, instr_pc: u32, callee: Value) -> JsError {
    let text = callee_text(vm, instr_pc, false).unwrap_or_else(|| value_text(vm, callee));
    JsError::new(ErrorKind::TypeError, format!("{text} is not a function"))
}

/// The error for `new` with a `callee` that is not a constructor.
pub(super) fn not_a_constructor(vm: &mut Vm, instr_pc: u32, callee: Value) -> JsError {
    let text = callee_text(vm, instr_pc, true).unwrap_or_else(|| value_text(vm, callee));
    JsError::new(ErrorKind::TypeError, format!("{text} is not a constructor"))
}

/// The error for a `callee` that native code calls, which has no text in the script.
pub(super) fn value_not_a_function(vm: &Vm, callee: Value) -> JsError {
    let text = value_text(vm, callee);
    JsError::new(ErrorKind::TypeError, format!("{text} is not a function"))
}

/// The error for calling the class whose constructor is `chunk`.
pub(super) fn class_without_new(vm: &Vm, chunk: ChunkId) -> JsError {
    let name = vm
        .chunks
        .get(chunk)
        .and_then(|chunk| vm.atoms.resolve(chunk.name()))
        .unwrap_or("");
    let text = if name.is_empty() {
        "Class constructors cannot be invoked without 'new'".to_owned()
    } else {
        format!("Class constructor {name} cannot be invoked without 'new'")
    };
    JsError::new(ErrorKind::TypeError, text)
}

/// Calls that the engine adds, such as those of an iterator, have an empty span and no text.
fn callee_text(vm: &mut Vm, instr_pc: u32, construct: bool) -> Option<String> {
    let chunk = vm.chunks.get(vm.frames.last()?.chunk)?;
    let span = *chunk.as_resident()?.spans.get(instr_pc as usize)?;
    let (source, _) = chunk.text.clone()?;
    let text = source.get(span.start as usize..span.end as usize)?;
    if text.is_empty() {
        return None;
    }
    if text.len() > MAX_CALLEE_BYTES {
        return Some(UNNAMED.to_owned());
    }
    let (arena, expr) = parse_callee_text(text, &mut vm.atoms)?;
    let callee = match arena.expr(expr).kind {
        ExprKind::New { callee, .. } if construct => callee,
        _ if construct => return None,
        _ => expr,
    };
    let mut printer = Printer {
        arena: &arena,
        atoms: &vm.atoms,
        text,
        out: String::new(),
    };
    printer.print(callee);
    Some(printer.out)
}

fn value_text(vm: &Vm, value: Value) -> String {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return format!("string \"{text}\"");
    }
    if let Some(flag) = value.as_bool() {
        return format!("boolean {flag}");
    }
    if let Some(number) = value.as_f64() {
        return format!("number {}", number_to_string(number, 10));
    }
    if value.is_null() {
        return "object null".to_owned();
    }
    if value.is_undefined() {
        return "undefined".to_owned();
    }
    "object".to_owned()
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

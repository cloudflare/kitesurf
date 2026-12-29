// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flat `u32`-indexed arena AST for ES2025 syntax.

use crate::atom::Atom;
use crate::error::Span;

mod arena;
mod strings;
pub mod visit;
pub use arena::{ArenaMark, AstArena};
pub use strings::StringPool;
pub(crate) use strings::PoolStr;

/// Index of an expression node in `AstArena::exprs`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct ExprId(pub u32);

/// Index of a statement node in `AstArena::stmts`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct StmtId(pub u32);

/// Index of a binding pattern node in `AstArena::pats`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct PatId(pub u32);

/// Index of a function node in `AstArena::functions`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct FnId(pub u32);

/// Index of a class node in `AstArena::classes`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct ClassId(pub u32);

/// Index of an object property node in `AstArena::props`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct PropId(pub u32);

/// Index of a module item node in `AstArena::module_items`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct ModuleItemId(pub u32);

/// Index of an interned UTF-16 literal string in `AstArena::strings`.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct StrId(pub u32);

impl StrId {
    /// Sentinel for an absent string id.
    pub const NONE: Self = Self(u32::MAX);

    /// Returns `true` when this id is the absent sentinel.
    #[inline]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }
}

macro_rules! node_id {
    ($name:ident) => {
        impl $name {
            /// Sentinel for an absent node.
            pub const NONE: Self = Self(u32::MAX);

            /// Returns `true` when this id is the absent sentinel.
            #[inline]
            pub const fn is_none(self) -> bool {
                self.0 == u32::MAX
            }
        }
    };
}

node_id!(ExprId);
node_id!(StmtId);
node_id!(PatId);
node_id!(FnId);
node_id!(ClassId);
node_id!(PropId);
node_id!(ModuleItemId);

/// Contiguous slice within a pooled arena index vector.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Range {
    pub start: u32,
    pub len: u32,
}

impl Range {
    /// Empty range at the origin.
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    /// Constructs a range `[start, start + len)`.
    #[inline]
    pub const fn new(start: u32, len: u32) -> Self {
        Self { start, len }
    }

    /// Returns `true` when the range holds no items.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// RegExp literal flags bitset.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct RegExpFlags(pub u16);

impl RegExpFlags {
    pub const HAS_INDICES: u16 = 1 << 0;
    pub const GLOBAL: u16 = 1 << 1;
    pub const IGNORE_CASE: u16 = 1 << 2;
    pub const MULTILINE: u16 = 1 << 3;
    pub const DOT_ALL: u16 = 1 << 4;
    pub const UNICODE: u16 = 1 << 5;
    pub const UNICODE_SETS: u16 = 1 << 6;
    pub const STICKY: u16 = 1 << 7;
}

/// Expression node with source span.
#[derive(Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

/// Expression syntax kinds.
#[derive(Debug)]
pub enum ExprKind {
    Number(f64),
    BigInt(StrId),
    String(StrId),
    RegExp {
        pattern: StrId,
        flags: RegExpFlags,
    },
    Boolean(bool),
    Null,
    This,
    Super,
    Identifier(Atom),
    PrivateName(Atom),
    Array {
        elems: Range,
    },
    ConstArray(u32),
    Object {
        props: Range,
    },
    Template {
        parts: Range,
    },
    TaggedTemplate {
        tag: ExprId,
        parts: Range,
    },
    Function(FnId),
    Arrow(FnId),
    Class(ClassId),
    Unary {
        op: UnaryOp,
        arg: ExprId,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        arg: ExprId,
    },
    Binary {
        op: BinaryOp,
        left: ExprId,
        right: ExprId,
    },
    Logical {
        op: LogicalOp,
        left: ExprId,
        right: ExprId,
    },
    Assign {
        op: AssignOp,
        target: ExprId,
        value: ExprId,
    },
    Conditional {
        test: ExprId,
        consequent: ExprId,
        alternate: ExprId,
    },
    Sequence {
        items: Range,
    },
    Member {
        object: ExprId,
        property: MemberProp,
        optional: bool,
    },
    Call {
        callee: ExprId,
        args: Range,
        optional: bool,
    },
    New {
        callee: ExprId,
        args: Range,
    },
    Spread {
        arg: ExprId,
    },
    Yield {
        arg: ExprId,
        delegate: bool,
    },
    Await {
        arg: ExprId,
    },
    ImportCall {
        args: Range,
    },
    MetaProperty {
        meta: Atom,
        property: Atom,
    },
    Paren {
        inner: ExprId,
    },
}

/// Array literal or pattern element.
#[derive(Debug)]
pub enum ArrayElem {
    Hole,
    Expr(ExprId),
}

/// Template literal part: alternating quasi and substitution expression.
#[derive(Debug)]
pub enum TemplatePart {
    Quasi(TemplateQuasi),
    Expr(ExprId),
}

/// One template quasi with cooked and raw text.
#[derive(Debug)]
pub struct TemplateQuasi {
    pub cooked: Option<StrId>,
    pub raw: StrId,
}

/// Member expression property access.
#[derive(Clone, Copy, Debug)]
pub enum MemberProp {
    Ident(Atom),
    Private(Atom),
    Expr(ExprId),
}

/// Unary operator kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnaryOp {
    Delete,
    Void,
    Typeof,
    Plus,
    Minus,
    BitNot,
    Not,
}

/// Update operator kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UpdateOp {
    Increment,
    Decrement,
}

/// Binary operator kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Shl,
    Shr,
    Ushr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Neq,
    StrictEq,
    StrictNeq,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Instanceof,
}

impl BinaryOp {
    /// Returns the assignment operator matching this binary operator.
    #[inline]
    pub const fn assign_op(self) -> Option<AssignOp> {
        match self {
            Self::Add => Some(AssignOp::Add),
            Self::Sub => Some(AssignOp::Sub),
            Self::Mul => Some(AssignOp::Mul),
            Self::Div => Some(AssignOp::Div),
            Self::Mod => Some(AssignOp::Mod),
            Self::Exp => Some(AssignOp::Exp),
            Self::Shl => Some(AssignOp::Shl),
            Self::Shr => Some(AssignOp::Shr),
            Self::Ushr => Some(AssignOp::Ushr),
            Self::BitAnd => Some(AssignOp::BitAnd),
            Self::BitOr => Some(AssignOp::BitOr),
            Self::BitXor => Some(AssignOp::BitXor),
            _ => None,
        }
    }
}

/// Logical operator kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LogicalOp {
    And,
    Or,
    Nullish,
}

/// Assignment operator kinds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Shl,
    Shr,
    Ushr,
    BitAnd,
    BitOr,
    BitXor,
    And,
    Or,
    Nullish,
}

/// Statement node with source span.
#[derive(Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

/// Statement syntax kinds.
#[derive(Debug)]
pub enum StmtKind {
    Block {
        body: Range,
    },
    Empty,
    Expr {
        expr: ExprId,
    },
    VarDecl {
        kind: VarKind,
        decls: Range,
    },
    If {
        test: ExprId,
        consequent: StmtId,
        alternate: StmtId,
    },
    For {
        init: ForInit,
        test: ExprId,
        update: ExprId,
        body: StmtId,
    },
    ForIn {
        left: ForHead,
        right: ExprId,
        body: StmtId,
    },
    ForOf {
        left: ForHead,
        right: ExprId,
        body: StmtId,
        is_await: bool,
    },
    While {
        test: ExprId,
        body: StmtId,
    },
    DoWhile {
        body: StmtId,
        test: ExprId,
    },
    Switch {
        discriminant: ExprId,
        cases: Range,
    },
    Try {
        block: StmtId,
        handler: Option<CatchClause>,
        finalizer: StmtId,
    },
    Throw {
        arg: ExprId,
    },
    Return {
        arg: ExprId,
    },
    Break {
        label: Option<Atom>,
    },
    Continue {
        label: Option<Atom>,
    },
    With {
        object: ExprId,
        body: StmtId,
    },
    Debugger,
    Labeled {
        label: Atom,
        body: StmtId,
    },
    FunctionDecl {
        func: FnId,
    },
    ClassDecl {
        class: ClassId,
    },
}

/// Variable declaration kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VarKind {
    Var,
    Let,
    Const,
    Using,
    AwaitUsing,
}

impl VarKind {
    /// Returns `true` for `using` and `await using` declarations.
    #[inline]
    pub const fn is_using(self) -> bool {
        matches!(self, Self::Using | Self::AwaitUsing)
    }

    /// Returns `true` for `await using` declarations.
    #[inline]
    pub const fn is_await_using(self) -> bool {
        matches!(self, Self::AwaitUsing)
    }
}

/// `for` statement initializer.
#[derive(Debug)]
pub enum ForInit {
    None,
    Expr(ExprId),
    Var(VarKind, Range),
}

/// `for-in` / `for-of` binding head.
#[derive(Debug)]
pub enum ForHead {
    Var(VarKind, Range),
    Expr(ExprId),
}

/// Variable declarator entry.
#[derive(Debug)]
pub struct VarDeclarator {
    pub pat: PatId,
    pub init: ExprId,
}

/// Switch case entry.
#[derive(Debug)]
pub struct SwitchCase {
    pub test: ExprId,
    pub consequent: Range,
}

/// Catch clause entry.
#[derive(Debug)]
pub struct CatchClause {
    pub param: PatId,
    pub body: StmtId,
    pub span: Span,
}

/// Binding pattern node with source span.
#[derive(Debug)]
pub struct Pat {
    pub kind: PatKind,
    pub span: Span,
}

/// Binding pattern syntax kinds.
#[derive(Debug)]
pub enum PatKind {
    Ident(Atom),
    Array { elems: Range },
    Object { props: Range },
    Default { pat: PatId, init: ExprId },
    Rest(PatId),
}

/// Object pattern property entry.
#[derive(Debug)]
pub enum PatProp {
    KeyValue { key: PropKey, value: PatId },
    Shorthand { name: Atom, init: ExprId },
    Rest(PatId),
}

/// Property key form.
#[derive(Clone, Copy, Debug)]
pub enum PropKey {
    Ident(Atom),
    String(StrId),
    Number(f64),
    Computed(ExprId),
    Private(Atom),
}

/// Parser-recorded facts for lazy compilation of a function.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LazyBits(pub u16);

impl LazyBits {
    /// Function or arrow declaration/expression; methods and accessors clear.
    pub const ALLOWED: u16 = 1 << 0;
    /// Direct callee of `Call` or `Construct`.
    pub const IMMEDIATE: u16 = 1 << 1;
    /// `eval`, `with`, private names, or a dynamic descendant.
    pub const DYNAMIC: u16 = 1 << 2;
    pub const ALLOW_SUPER: u16 = 1 << 4;
    pub const ALLOW_SUPER_CALL: u16 = 1 << 5;
    pub const CLASS_INIT: u16 = 1 << 6;
    pub const AWAIT_RESERVED: u16 = 1 << 7;
    pub const YIELD_RESERVED: u16 = 1 << 8;
    pub const IN_FUNCTION: u16 = 1 << 9;
    pub const IS_MODULE: u16 = 1 << 10;
    /// Body was zero-AST preparsed and must be compiled lazily from source.
    pub const PREPARSED: u16 = 1 << 11;
    /// Top-level preparsed function whose body skipped free-reference collection.
    /// `make_lazy_stub` derives any visible script/eval bindings directly from parent scopes.
    pub const NO_REFS: u16 = 1 << 12;

    /// Returns `true` when `flag` is set.
    pub const fn has(self, flag: u16) -> bool {
        (self.0 & flag) != 0
    }

    /// Sets `flag`.
    pub fn set(&mut self, flag: u16) {
        self.0 |= flag;
    }
}

/// Where a function appeared in the source.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FunctionKind {
    Declaration,
    Expression,
    Arrow,
    Method,
}

/// Function node stored in the arena.
#[derive(Debug)]
pub struct FunctionAst {
    pub name: Option<Atom>,
    pub params: Range,
    pub(in crate::parser) body: Range,
    pub(in crate::parser) expr_body: ExprId,
    pub strict: bool,
    pub is_async: bool,
    pub is_generator: bool,
    pub is_arrow: bool,
    pub kind: FunctionKind,
    pub span: Span,
    pub mentions_arguments: bool,
    /// Reads `new.target` here or in an inner arrow.
    pub mentions_new_target: bool,
    pub mentions_super: bool,
    pub has_direct_eval: bool,
    pub has_var: bool,
    pub lazy: LazyBits,
    pub free_refs: Range,
}

/// Parsed body of a function, or its preparsed free-reference summary when skipped.
/// Forces callers outside the parser to handle preparsed functions explicitly.
#[derive(Debug, Clone, Copy)]
pub enum FunctionBody<'a> {
    Stmts {
        range: Range,
        stmts: &'a [StmtId],
    },
    Expr(ExprId),
    Preparsed {
        free_refs: &'a [Atom],
        no_refs: bool,
    },
}

impl FunctionAst {
    /// Returns the parsed statements or expression, or the preparsed summary if skipped.
    /// Compiler passes use this instead of reading `body` directly so skips are never silent.
    #[inline]
    pub fn body<'a>(&self, arena: &'a AstArena) -> FunctionBody<'a> {
        if self.lazy.has(LazyBits::PREPARSED) {
            return FunctionBody::Preparsed {
                free_refs: arena.names(self.free_refs),
                no_refs: self.lazy.has(LazyBits::NO_REFS),
            };
        }
        if !self.expr_body.is_none() {
            FunctionBody::Expr(self.expr_body)
        } else {
            FunctionBody::Stmts {
                range: self.body,
                stmts: arena.stmt_items(self.body),
            }
        }
    }
}

/// Class node stored in the arena.
#[derive(Debug)]
pub struct ClassAst {
    pub name: Option<Atom>,
    pub heritage: ExprId,
    pub elems: Range,
    pub span: Span,
}

/// Class element entry.
#[derive(Debug)]
pub enum ClassElementAst {
    Method {
        key: PropKey,
        kind: MethodKind,
        is_static: bool,
        func: FnId,
    },
    Field {
        key: PropKey,
        value: ExprId,
        is_static: bool,
        is_accessor: bool,
    },
    StaticBlock {
        body: Range,
        span: Span,
    },
}

/// Method classification.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MethodKind {
    Method,
    Get,
    Set,
    Constructor,
}

/// Object literal property entry.
#[derive(Debug)]
pub enum PropAst {
    Init {
        key: PropKey,
        value: ExprId,
        shorthand: bool,
    },
    Method {
        key: PropKey,
        kind: MethodKind,
        func: FnId,
    },
    Spread {
        arg: ExprId,
    },
    CoverInitialized {
        name: Atom,
        init: ExprId,
    },
}

/// Top-level module item.
#[derive(Debug)]
pub enum ModuleItem {
    Stmt(StmtId),
    Import(ImportDecl),
    Export(ExportDecl),
}

/// Module export name: identifier/keyword or string literal.
#[derive(Clone, Copy, Debug)]
pub enum ModuleExportName {
    Ident(Atom),
    String(StrId),
}

/// Import specifier entry.
#[derive(Debug)]
pub enum ImportSpecifier {
    Default(Atom),
    Namespace(Atom),
    Named {
        imported: ModuleExportName,
        local: Atom,
    },
}

/// Import declaration entry.
#[derive(Debug)]
pub struct ImportDecl {
    pub specifiers: Range,
    pub source: StrId,
    pub attrs: Range,
    pub span: Span,
}

/// Export specifier entry.
#[derive(Debug)]
pub struct ExportSpecifier {
    pub local: ModuleExportName,
    pub exported: ModuleExportName,
}

/// Export declaration form.
#[derive(Debug)]
pub enum ExportDecl {
    Declaration(StmtId),
    DefaultExpr(ExprId),
    DefaultFunction(FnId),
    DefaultClass(ClassId),
    Named {
        specifiers: Range,
        source: Option<StrId>,
        attrs: Range,
    },
    All {
        exported: Option<ModuleExportName>,
        source: StrId,
        attrs: Range,
    },
}

/// Import attribute `{ key: "value" }` entry.
#[derive(Debug)]
pub struct ImportAttrAst {
    pub key: ModuleExportName,
    pub value: StrId,
}

/// Parsed script or module program.
#[derive(Debug)]
pub struct Program {
    pub arena: AstArena,
    pub body: Range,
    pub module_body: Range,
    pub is_module: bool,
    pub strict: bool,
    pub has_top_level_await: bool,
}

impl Program {
    /// Returns the script statement ids.
    #[inline]
    pub fn statements(&self) -> &[StmtId] {
        let range = self.body;
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.arena.stmt_list[start..end]
    }

    /// Returns the module item ids.
    #[inline]
    pub fn module_items(&self) -> &[ModuleItemId] {
        let range = self.module_body;
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.arena.module_item_list[start..end]
    }
}

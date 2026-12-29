// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arena storage and pooled ranges; literal strings live in the sibling `strings` module.
//! Arena nodes own their pooled index vectors for speculative rollback.

#![allow(private_interfaces)]

use core::ops::{Deref, DerefMut};
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::{
    ArrayElem, ClassAst, ClassElementAst, ClassId, ExportSpecifier, Expr, ExprId, ExprKind, FnId,
    FunctionAst, ImportAttrAst, ImportSpecifier, ModuleItem, ModuleItemId, Pat, PatId, PatKind,
    PatProp, PropAst, PropId, Range, Stmt, StmtId, StmtKind, StrId, SwitchCase, TemplatePart,
    VarDeclarator,
};
use super::strings::StringPool;
use crate::atom::Atom;
use crate::compiler::bytecode::ConstArray;
use crate::error::Span;

/// Flat arena owning every parsed AST node and pooled list.
#[derive(Debug)]
pub struct AstArena {
    inner: Box<AstArenaInner>,
}

/// The fields of an arena, reached through `Deref`.
#[derive(Debug)]
pub struct AstArenaInner {
    pub exprs: Vec<Expr>,
    pub expr_list: Vec<ExprId>,
    pub stmts: Vec<Stmt>,
    pub stmt_list: Vec<StmtId>,
    pub pats: Vec<Pat>,
    pub pat_list: Vec<PatId>,
    pub functions: Vec<FunctionAst>,
    pub classes: Vec<ClassAst>,
    pub class_elem_list: Vec<ClassElementAst>,
    pub props: Vec<PropAst>,
    pub prop_list: Vec<PropId>,
    pub module_items: Vec<ModuleItem>,
    pub module_item_list: Vec<ModuleItemId>,
    pub declarator_list: Vec<VarDeclarator>,
    pub case_list: Vec<SwitchCase>,
    pub template_list: Vec<TemplatePart>,
    pub array_elem_list: Vec<ArrayElem>,
    pub const_arrays: Vec<ConstArray>,
    pub pat_prop_list: Vec<PatProp>,
    pub import_spec_list: Vec<ImportSpecifier>,
    pub export_spec_list: Vec<ExportSpecifier>,
    pub import_attr_list: Vec<ImportAttrAst>,
    pub name_list: Vec<Atom>,
    pub strings: StringPool,
    source_hint: u32,
    has_cold_lists: bool,
    cold_cap_bytes: usize,
}

impl Deref for AstArena {
    type Target = AstArenaInner;
    fn deref(&self) -> &AstArenaInner {
        &self.inner
    }
}

impl DerefMut for AstArena {
    fn deref_mut(&mut self) -> &mut AstArenaInner {
        &mut self.inner
    }
}

impl Default for AstArena {
    fn default() -> Self {
        Self::new()
    }
}

/// Saved arena lengths for speculative parse rollback.
#[derive(Clone, Copy, Debug)]
pub struct ArenaMark {
    exprs: usize,
    expr_list: usize,
    stmts: usize,
    stmt_list: usize,
    pats: usize,
    pat_list: usize,
    functions: usize,
    classes: usize,
    class_elem_list: usize,
    props: usize,
    prop_list: usize,
    module_items: usize,
    module_item_list: usize,
    declarator_list: usize,
    case_list: usize,
    template_list: usize,
    array_elem_list: usize,
    const_arrays: usize,
    pat_prop_list: usize,
    import_spec_list: usize,
    export_spec_list: usize,
    import_attr_list: usize,
    name_list: usize,
    strings: (usize, usize, usize),
}

fn append_slice<T: Copy>(dst: &mut Vec<T>, items: &[T]) -> Range {
    let start = dst.len() as u32;
    dst.extend_from_slice(items);
    Range::new(start, dst.len() as u32 - start)
}

fn append_owned<T>(dst: &mut Vec<T>, items: impl IntoIterator<Item = T>) -> Range {
    let start = dst.len() as u32;
    dst.extend(items);
    Range::new(start, dst.len() as u32 - start)
}

const EXPRS_QUARTER_AT: usize = 64 * 1024;
const STMTS_QUARTER_AT: usize = 8 * 1024;
const FNS_QUARTER_AT: usize = 8 * 1024;
const PATS_QUARTER_AT: usize = 24 * 1024;
const ADAPTIVE_SOURCE_MIN: usize = 128 * 1024;
const ADAPTIVE_INIT_EXPRS: usize = 32 * 1024;
const ADAPTIVE_INIT_LISTS: usize = 8 * 1024;
const ADAPTIVE_INIT_STMTS: usize = 4 * 1024;
const ADAPTIVE_INIT_STMT_LIST: usize = 4 * 1024;
const MAX_EXPR_HINT: usize = 2 * 1024 * 1024;
const MAX_LIST_HINT: usize = 512 * 1024;
const MAX_STMT_HINT: usize = 256 * 1024;
const MAX_EXPR_MARGIN: usize = 36 * 1024;
const MAX_LIST_MARGIN: usize = 16 * 1024;
const MAX_STMT_MARGIN: usize = 4 * 1024;
/// Caps for an arena kept between parses, so one huge script cannot pin memory.
const RETAINED_MAX_BYTES: usize = 256 * 1024;
const RETAINED_MAX_NODES: usize = 4096;

fn projected_capacity(
    count: usize,
    done: usize,
    total: usize,
    max_cap: usize,
    max_margin: usize,
) -> usize {
    if count == 0 || done == 0 || done >= total {
        return 0;
    }
    let est = ((count as u64).saturating_mul(total as u64) / done as u64) as usize;
    let margin = ((est.saturating_mul(3)) >> 3).min(max_margin);
    est.saturating_add(margin).min(max_cap)
}

fn reserve_if_larger<T>(list: &mut Vec<T>, target: usize) {
    let cap = list.capacity();
    if target > cap.saturating_add(cap / 4) {
        list.reserve_exact(target - list.len());
    }
}

/// Grows a large AST list by a quarter instead of doubling so huge scripts do not keep
/// half a vector unused or copy into a 2x block alongside the old one.
#[cold]
#[inline(never)]
fn grow_arena_list<T>(list: &mut Vec<T>, quarter_at: usize) {
    let len = list.len();
    if len >= quarter_at {
        list.reserve_exact(len / 4);
    } else {
        list.reserve(1);
    }
}

#[inline(always)]
pub(super) fn reset_vec<T>(v: &mut Vec<T>, max_bytes: usize) -> usize {
    if v.capacity() == 0 {
        return 0;
    }
    let bytes = v.capacity().saturating_mul(core::mem::size_of::<T>());
    if bytes > max_bytes {
        *v = Vec::new();
        0
    } else {
        v.clear();
        bytes
    }
}

impl AstArena {
    /// Creates an empty arena with a reserved empty string id.
    pub fn new() -> Self {
        let inner = AstArenaInner {
            exprs: Vec::new(),
            expr_list: Vec::new(),
            stmts: Vec::new(),
            stmt_list: Vec::new(),
            pats: Vec::new(),
            pat_list: Vec::new(),
            functions: Vec::new(),
            classes: Vec::new(),
            class_elem_list: Vec::new(),
            props: Vec::new(),
            prop_list: Vec::new(),
            module_items: Vec::new(),
            module_item_list: Vec::new(),
            declarator_list: Vec::new(),
            case_list: Vec::new(),
            template_list: Vec::new(),
            array_elem_list: Vec::new(),
            const_arrays: Vec::new(),
            pat_prop_list: Vec::new(),
            import_spec_list: Vec::new(),
            export_spec_list: Vec::new(),
            import_attr_list: Vec::new(),
            name_list: Vec::new(),
            strings: StringPool::new(),
            source_hint: 0,
            has_cold_lists: false,
            cold_cap_bytes: 0,
        };
        Self {
            inner: Box::new(inner),
        }
    }

    pub(crate) fn addr(&self) -> usize {
        &*self.inner as *const AstArenaInner as usize
    }

    pub(crate) fn drop_lists(&mut self) {
        self.exprs = Vec::new();
        self.expr_list = Vec::new();
        self.stmts = Vec::new();
        self.stmt_list = Vec::new();
        self.pats = Vec::new();
        self.pat_list = Vec::new();
        self.functions = Vec::new();
        self.classes = Vec::new();
        self.class_elem_list = Vec::new();
        self.props = Vec::new();
        self.prop_list = Vec::new();
        self.module_items = Vec::new();
        self.module_item_list = Vec::new();
        self.declarator_list = Vec::new();
        self.case_list = Vec::new();
        self.template_list = Vec::new();
        self.array_elem_list = Vec::new();
        self.const_arrays = Vec::new();
        self.pat_prop_list = Vec::new();
        self.import_spec_list = Vec::new();
        self.export_spec_list = Vec::new();
        self.import_attr_list = Vec::new();
        self.name_list = Vec::new();
        self.strings.drop_lists();
        self.source_hint = 0;
        self.has_cold_lists = false;
        self.cold_cap_bytes = 0;
    }

    /// Creates an arena that has room for most of the tree of minified code. For other code it
    /// is too large, but memory that nothing writes to costs little until it is freed again.
    pub(crate) fn with_source_hint(source_len: usize) -> Self {
        let mut arena = Self::new();
        arena.reserve_for_source(source_len);
        arena
    }

    pub(crate) fn reserve_for_source(&mut self, source_len: usize) {
        if source_len < 256 {
            return;
        }
        self.has_cold_lists = true;
        let small = source_len.min(256 * 1024);
        let (expr_list, stmts, stmt_list, exprs) = if source_len >= ADAPTIVE_SOURCE_MIN {
            self.source_hint = source_len.min(u32::MAX as usize) as u32;
            (
                (source_len / 32).min(ADAPTIVE_INIT_LISTS),
                (source_len / 32).min(ADAPTIVE_INIT_STMTS),
                (source_len / 32).min(ADAPTIVE_INIT_STMT_LIST),
                (source_len / 5).min(ADAPTIVE_INIT_EXPRS),
            )
        } else {
            (
                source_len / 32,
                source_len / 32,
                source_len / 32,
                source_len / 5,
            )
        };
        self.expr_list.reserve(expr_list);
        self.stmts.reserve(stmts);
        self.stmt_list.reserve(stmt_list);
        self.pats.reserve(small / 48);
        self.pat_list.reserve(small / 96);
        self.functions.reserve(small / 192);
        self.classes.reserve(small / 1024);
        self.class_elem_list.reserve(small / 384);
        self.props.reserve(small / 224);
        self.prop_list.reserve(small / 224);
        self.declarator_list.reserve(small / 96);
        self.array_elem_list.reserve(small / 512);
        self.strings.reserve_strs(small / 96);
        // Reserve `exprs` last so it sits at the heap tail and can grow in place
        // without being pinned by smaller AST lists allocated alongside it.
        self.exprs.reserve(exprs);
    }

    pub(crate) fn clear_for_reuse(&mut self) -> bool {
        let mut total = reset_vec(&mut self.exprs, 64 * 1024);
        total += reset_vec(&mut self.expr_list, 32 * 1024);
        total += reset_vec(&mut self.stmts, 32 * 1024);
        total += reset_vec(&mut self.stmt_list, 32 * 1024);
        total += reset_vec(&mut self.pats, 32 * 1024);
        total += reset_vec(&mut self.pat_list, 32 * 1024);
        total += reset_vec(&mut self.functions, 32 * 1024);
        if self.has_cold_lists {
            let mut cold = reset_vec(&mut self.classes, 32 * 1024);
            cold += reset_vec(&mut self.class_elem_list, 32 * 1024);
            cold += reset_vec(&mut self.props, 32 * 1024);
            cold += reset_vec(&mut self.prop_list, 32 * 1024);
            cold += reset_vec(&mut self.module_items, 32 * 1024);
            cold += reset_vec(&mut self.module_item_list, 32 * 1024);
            cold += reset_vec(&mut self.declarator_list, 32 * 1024);
            cold += reset_vec(&mut self.case_list, 32 * 1024);
            cold += reset_vec(&mut self.template_list, 32 * 1024);
            cold += reset_vec(&mut self.array_elem_list, 32 * 1024);
            cold += reset_vec(&mut self.const_arrays, 32 * 1024);
            cold += reset_vec(&mut self.pat_prop_list, 32 * 1024);
            cold += reset_vec(&mut self.import_spec_list, 32 * 1024);
            cold += reset_vec(&mut self.export_spec_list, 32 * 1024);
            cold += reset_vec(&mut self.import_attr_list, 32 * 1024);
            cold += reset_vec(&mut self.name_list, 32 * 1024);
            self.cold_cap_bytes = cold;
            self.has_cold_lists = false;
            total += cold;
        } else {
            total += self.cold_cap_bytes;
        }
        total += self.strings.clear_for_reuse();
        self.source_hint = 0;
        total <= 128 * 1024
    }

    /// Clears every pooled list, keeping the backing capacities for the next parse.
    pub fn clear(&mut self) {
        self.clear_for_reuse();
        self.shrink_if_large();
    }

    /// Drops pooled storage when a one-off script left more than the reuse caps behind.
    pub fn shrink_if_large(&mut self) {
        if self.retained_bytes() > RETAINED_MAX_BYTES || self.exprs.capacity() > RETAINED_MAX_NODES
        {
            self.drop_lists();
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        fn bytes<T>(list: &Vec<T>) -> usize {
            list.capacity().saturating_mul(core::mem::size_of::<T>())
        }
        bytes(&self.exprs)
            + bytes(&self.expr_list)
            + bytes(&self.stmts)
            + bytes(&self.stmt_list)
            + bytes(&self.pats)
            + bytes(&self.pat_list)
            + bytes(&self.functions)
            + bytes(&self.classes)
            + bytes(&self.class_elem_list)
            + bytes(&self.props)
            + bytes(&self.prop_list)
            + bytes(&self.module_items)
            + bytes(&self.module_item_list)
            + bytes(&self.declarator_list)
            + bytes(&self.case_list)
            + bytes(&self.template_list)
            + bytes(&self.array_elem_list)
            + bytes(&self.const_arrays)
            + bytes(&self.pat_prop_list)
            + bytes(&self.import_spec_list)
            + bytes(&self.export_spec_list)
            + bytes(&self.import_attr_list)
            + bytes(&self.name_list)
            + self.strings.retained_bytes()
    }

    /// Captures current arena lengths for rollback.
    pub fn mark(&self) -> ArenaMark {
        ArenaMark {
            exprs: self.exprs.len(),
            expr_list: self.expr_list.len(),
            stmts: self.stmts.len(),
            stmt_list: self.stmt_list.len(),
            pats: self.pats.len(),
            pat_list: self.pat_list.len(),
            functions: self.functions.len(),
            classes: self.classes.len(),
            class_elem_list: self.class_elem_list.len(),
            props: self.props.len(),
            prop_list: self.prop_list.len(),
            module_items: self.module_items.len(),
            module_item_list: self.module_item_list.len(),
            declarator_list: self.declarator_list.len(),
            case_list: self.case_list.len(),
            template_list: self.template_list.len(),
            array_elem_list: self.array_elem_list.len(),
            const_arrays: self.const_arrays.len(),
            pat_prop_list: self.pat_prop_list.len(),
            import_spec_list: self.import_spec_list.len(),
            export_spec_list: self.export_spec_list.len(),
            import_attr_list: self.import_attr_list.len(),
            name_list: self.name_list.len(),
            strings: self.strings.mark(),
        }
    }

    /// Truncates every vector back to a previously captured mark.
    pub fn rewind(&mut self, mark: ArenaMark) {
        self.exprs.truncate(mark.exprs);
        self.expr_list.truncate(mark.expr_list);
        self.stmts.truncate(mark.stmts);
        self.stmt_list.truncate(mark.stmt_list);
        self.pats.truncate(mark.pats);
        self.pat_list.truncate(mark.pat_list);
        self.functions.truncate(mark.functions);
        self.classes.truncate(mark.classes);
        self.class_elem_list.truncate(mark.class_elem_list);
        self.props.truncate(mark.props);
        self.prop_list.truncate(mark.prop_list);
        self.module_items.truncate(mark.module_items);
        self.module_item_list.truncate(mark.module_item_list);
        self.declarator_list.truncate(mark.declarator_list);
        self.case_list.truncate(mark.case_list);
        self.template_list.truncate(mark.template_list);
        self.array_elem_list.truncate(mark.array_elem_list);
        self.const_arrays.truncate(mark.const_arrays);
        self.pat_prop_list.truncate(mark.pat_prop_list);
        self.import_spec_list.truncate(mark.import_spec_list);
        self.export_spec_list.truncate(mark.export_spec_list);
        self.import_attr_list.truncate(mark.import_attr_list);
        self.name_list.truncate(mark.name_list);
        self.strings.rewind(mark.strings);
    }

    pub(crate) fn push_const_array(&mut self, array: ConstArray, span: Span) -> ExprId {
        self.has_cold_lists = true;
        let index = self.const_arrays.len() as u32;
        self.const_arrays.push(array);
        self.push_expr(ExprKind::ConstArray(index), span)
    }

    #[inline]
    pub(crate) fn push_expr(&mut self, kind: ExprKind, span: Span) -> ExprId {
        if self.exprs.len() == self.exprs.capacity() {
            self.grow_exprs(span.end);
        }
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(Expr { kind, span });
        id
    }

    #[cold]
    #[inline(never)]
    fn grow_exprs(&mut self, pos: u32) {
        let total = self.source_hint as usize;
        if total == 0 {
            grow_arena_list(&mut self.exprs, EXPRS_QUARTER_AT);
            return;
        }
        let pos = if pos != 0 {
            pos as usize
        } else {
            self.exprs.last().map_or(0, |expr| expr.span.end as usize)
        };
        let done = pos.min(total);
        if done < total / 8 {
            grow_arena_list(&mut self.exprs, EXPRS_QUARTER_AT);
            return;
        }
        // Clear `source_hint` so projection runs once and never triggers repeated
        // secondary-list reallocations in the middle of parsing.
        self.source_hint = 0;
        let max_stmts = (total / 64).min(MAX_STMT_HINT);
        let max_lists = (total / 18).min(MAX_LIST_HINT);
        let max_exprs = (total / 6).min(MAX_EXPR_HINT);
        let stmts_want =
            projected_capacity(self.stmts.len(), done, total, max_stmts, MAX_STMT_MARGIN);
        let expr_list_want = projected_capacity(
            self.expr_list.len(),
            done,
            total,
            max_lists,
            MAX_LIST_MARGIN,
        );
        let stmt_list_want = projected_capacity(
            self.stmt_list.len(),
            done,
            total,
            max_lists,
            MAX_LIST_MARGIN,
        );
        // Reserve secondary lists before `exprs` so the projected `exprs` block lands
        // last at the heap tail and can extend in place if a dense tail exceeds it.
        reserve_if_larger(&mut self.stmts, stmts_want);
        reserve_if_larger(&mut self.expr_list, expr_list_want);
        reserve_if_larger(&mut self.stmt_list, stmt_list_want);
        let len = self.exprs.len();
        let projected = projected_capacity(len, done, total, max_exprs, MAX_EXPR_MARGIN);
        let min_step = if len >= EXPRS_QUARTER_AT {
            len / 4
        } else {
            len.max(1)
        };
        let target = projected.max(len.saturating_add(min_step));
        if target > self.exprs.capacity() {
            self.exprs.reserve_exact(target - len);
        }
    }

    #[inline]
    pub(crate) fn push_stmt(&mut self, kind: StmtKind, span: Span) -> StmtId {
        if self.stmts.len() == self.stmts.capacity() {
            grow_arena_list(&mut self.stmts, STMTS_QUARTER_AT);
        }
        let id = StmtId(self.stmts.len() as u32);
        self.stmts.push(Stmt { kind, span });
        id
    }

    pub(crate) fn push_pat(&mut self, kind: PatKind, span: Span) -> PatId {
        if self.pats.len() == self.pats.capacity() {
            grow_arena_list(&mut self.pats, PATS_QUARTER_AT);
        }
        let id = PatId(self.pats.len() as u32);
        self.pats.push(Pat { kind, span });
        id
    }

    pub(crate) fn push_function(&mut self, func: FunctionAst) -> FnId {
        if self.functions.len() == self.functions.capacity() {
            grow_arena_list(&mut self.functions, FNS_QUARTER_AT);
        }
        let id = FnId(self.functions.len() as u32);
        self.functions.push(func);
        id
    }

    pub(crate) fn push_class(&mut self, class: ClassAst) -> ClassId {
        self.has_cold_lists = true;
        if self.classes.len() == self.classes.capacity() {
            grow_arena_list(&mut self.classes, FNS_QUARTER_AT);
        }
        let id = ClassId(self.classes.len() as u32);
        self.classes.push(class);
        id
    }

    pub(crate) fn push_prop(&mut self, prop: PropAst) -> PropId {
        self.has_cold_lists = true;
        if self.props.len() == self.props.capacity() {
            grow_arena_list(&mut self.props, FNS_QUARTER_AT);
        }
        let id = PropId(self.props.len() as u32);
        self.props.push(prop);
        id
    }

    pub(crate) fn push_module_item(&mut self, item: ModuleItem) -> ModuleItemId {
        self.has_cold_lists = true;
        if self.module_items.len() == self.module_items.capacity() {
            grow_arena_list(&mut self.module_items, FNS_QUARTER_AT);
        }
        let id = ModuleItemId(self.module_items.len() as u32);
        self.module_items.push(item);
        id
    }

    pub(crate) fn intern_str(&mut self, text: &str) -> Result<StrId, crate::parser::PError> {
        self.strings.push_str(text)
    }

    pub(crate) fn intern_units(&mut self, units: &[u16]) -> Result<StrId, crate::parser::PError> {
        self.strings.push_utf16(units)
    }

    #[inline]
    pub fn expr(&self, id: ExprId) -> &Expr {
        &self.exprs[id.0 as usize]
    }

    #[inline]
    pub fn stmt(&self, id: StmtId) -> &Stmt {
        &self.stmts[id.0 as usize]
    }

    #[inline]
    pub fn pat(&self, id: PatId) -> &Pat {
        &self.pats[id.0 as usize]
    }

    #[inline]
    pub fn expr_items(&self, range: Range) -> &[ExprId] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.expr_list[start..end]
    }

    #[inline]
    pub fn stmt_items(&self, range: Range) -> &[StmtId] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.stmt_list[start..end]
    }

    #[inline]
    pub fn pat_items(&self, range: Range) -> &[PatId] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.pat_list[start..end]
    }

    #[inline]
    pub fn prop_items(&self, range: Range) -> &[PropId] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.prop_list[start..end]
    }

    #[inline]
    pub fn module_item_ids(&self, range: Range) -> &[ModuleItemId] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.module_item_list[start..end]
    }

    #[inline]
    pub fn declarators(&self, range: Range) -> &[VarDeclarator] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.declarator_list[start..end]
    }

    #[inline]
    pub fn cases(&self, range: Range) -> &[SwitchCase] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.case_list[start..end]
    }

    #[inline]
    pub fn template_parts(&self, range: Range) -> &[TemplatePart] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.template_list[start..end]
    }

    #[inline]
    pub fn array_elems(&self, range: Range) -> &[ArrayElem] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.array_elem_list[start..end]
    }

    #[inline]
    pub fn pat_props(&self, range: Range) -> &[PatProp] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.pat_prop_list[start..end]
    }

    #[inline]
    pub fn class_elems(&self, range: Range) -> &[ClassElementAst] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.class_elem_list[start..end]
    }

    #[inline]
    pub fn import_specs(&self, range: Range) -> &[ImportSpecifier] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.import_spec_list[start..end]
    }

    #[inline]
    pub fn export_specs(&self, range: Range) -> &[ExportSpecifier] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.export_spec_list[start..end]
    }

    #[inline]
    pub fn import_attrs(&self, range: Range) -> &[ImportAttrAst] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.import_attr_list[start..end]
    }

    #[inline]
    pub fn names(&self, range: Range) -> &[Atom] {
        let start = range.start as usize;
        let end = start + range.len as usize;
        &self.name_list[start..end]
    }

    pub(crate) fn append_names(&mut self, items: impl IntoIterator<Item = Atom>) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.name_list, items)
    }

    pub(crate) fn append_exprs(&mut self, items: &[ExprId]) -> Range {
        append_slice(&mut self.expr_list, items)
    }

    pub(crate) fn append_stmts(&mut self, items: &[StmtId]) -> Range {
        append_slice(&mut self.stmt_list, items)
    }

    pub(crate) fn append_pats(&mut self, items: &[PatId]) -> Range {
        append_slice(&mut self.pat_list, items)
    }

    pub(crate) fn append_props(&mut self, items: &[PropId]) -> Range {
        self.has_cold_lists = true;
        append_slice(&mut self.prop_list, items)
    }

    pub(crate) fn append_module_items(&mut self, items: &[ModuleItemId]) -> Range {
        self.has_cold_lists = true;
        append_slice(&mut self.module_item_list, items)
    }

    pub(crate) fn append_declarators(
        &mut self,
        items: impl IntoIterator<Item = VarDeclarator>,
    ) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.declarator_list, items)
    }

    pub(crate) fn append_cases(&mut self, items: impl IntoIterator<Item = SwitchCase>) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.case_list, items)
    }

    pub(crate) fn append_template_parts(
        &mut self,
        items: impl IntoIterator<Item = TemplatePart>,
    ) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.template_list, items)
    }

    pub(crate) fn append_array_elems(
        &mut self,
        items: impl IntoIterator<Item = ArrayElem>,
    ) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.array_elem_list, items)
    }

    pub(crate) fn append_pat_props(&mut self, items: impl IntoIterator<Item = PatProp>) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.pat_prop_list, items)
    }

    pub(crate) fn append_class_elems(
        &mut self,
        items: impl IntoIterator<Item = ClassElementAst>,
    ) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.class_elem_list, items)
    }

    pub(crate) fn append_import_specs(
        &mut self,
        items: impl IntoIterator<Item = ImportSpecifier>,
    ) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.import_spec_list, items)
    }

    pub(crate) fn append_export_specs(
        &mut self,
        items: impl IntoIterator<Item = ExportSpecifier>,
    ) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.export_spec_list, items)
    }

    pub(crate) fn append_import_attrs(
        &mut self,
        items: impl IntoIterator<Item = ImportAttrAst>,
    ) -> Range {
        self.has_cold_lists = true;
        append_owned(&mut self.import_attr_list, items)
    }

    /// Convenience constructors used across parser submodules.
    pub(crate) fn expr_ident(&mut self, atom: crate::atom::Atom, span: Span) -> ExprId {
        self.push_expr(ExprKind::Identifier(atom), span)
    }

    pub(crate) fn expr_string(&mut self, id: StrId, span: Span) -> ExprId {
        self.push_expr(ExprKind::String(id), span)
    }

    pub(crate) fn expr_number(&mut self, value: f64, span: Span) -> ExprId {
        self.push_expr(ExprKind::Number(value), span)
    }

    pub(crate) fn stmt_expr(&mut self, expr: ExprId, span: Span) -> StmtId {
        self.push_stmt(StmtKind::Expr { expr }, span)
    }

    pub(crate) fn empty_stmt(&mut self, span: Span) -> StmtId {
        self.push_stmt(StmtKind::Empty, span)
    }

    pub(crate) fn pat_ident(&mut self, atom: crate::atom::Atom, span: Span) -> PatId {
        self.push_pat(PatKind::Ident(atom), span)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_expr_and_stmt_lists_grow_by_quarter() {
        let mut arena = AstArena::new();
        arena.exprs.reserve_exact(EXPRS_QUARTER_AT);
        for i in 0..EXPRS_QUARTER_AT {
            let id = arena.push_expr(ExprKind::Null, Span::new(i as u32, i as u32));
            assert_eq!(id.0, i as u32);
        }
        assert_eq!(arena.exprs.len(), EXPRS_QUARTER_AT);
        assert_eq!(arena.exprs.capacity(), EXPRS_QUARTER_AT);

        let mark = arena.mark();
        let id = arena.push_expr(ExprKind::Boolean(true), Span::new(1, 2));
        assert_eq!(id.0, EXPRS_QUARTER_AT as u32);
        assert_eq!(
            arena.exprs.capacity(),
            EXPRS_QUARTER_AT + EXPRS_QUARTER_AT / 4
        );
        assert!(matches!(arena.expr(id).kind, ExprKind::Boolean(true)));
        arena.rewind(mark);
        assert_eq!(arena.exprs.len(), EXPRS_QUARTER_AT);

        arena.stmts.reserve_exact(STMTS_QUARTER_AT);
        for i in 0..STMTS_QUARTER_AT {
            let sid = arena.push_stmt(StmtKind::Empty, Span::new(i as u32, i as u32));
            assert_eq!(sid.0, i as u32);
        }
        assert_eq!(arena.stmts.capacity(), STMTS_QUARTER_AT);

        let sid = arena.push_stmt(StmtKind::Debugger, Span::new(3, 4));
        assert_eq!(sid.0, STMTS_QUARTER_AT as u32);
        assert_eq!(
            arena.stmts.capacity(),
            STMTS_QUARTER_AT + STMTS_QUARTER_AT / 4
        );
        assert!(matches!(arena.stmt(sid).kind, StmtKind::Debugger));
    }

    #[test]
    fn source_hint_clamps_expr_reserve_for_small_large_and_huge_sources() {
        let tiny = AstArena::with_source_hint(100);
        assert_eq!(tiny.exprs.capacity(), 0);
        assert_eq!(tiny.source_hint, 0);
        let small = AstArena::with_source_hint(10_000);
        assert_eq!(small.exprs.capacity(), 2_000);
        assert_eq!(small.source_hint, 0);
        let boundary = AstArena::with_source_hint(128 * 1024);
        assert_eq!(boundary.exprs.capacity(), (128 * 1024) / 5);
        assert_eq!(boundary.source_hint, (128 * 1024) as u32);
        assert_eq!(
            AstArena::with_source_hint(350_000).exprs.capacity(),
            32 * 1024
        );
        assert_eq!(
            AstArena::with_source_hint(9_000_000).exprs.capacity(),
            32 * 1024
        );
        assert_eq!(
            AstArena::with_source_hint(100_000_000).exprs.capacity(),
            32 * 1024
        );
    }

    #[test]
    fn source_hint_uses_compact_initial_reserves_above_128k() {
        let tiny = AstArena::with_source_hint(100);
        assert_eq!(
            (
                tiny.expr_list.capacity(),
                tiny.stmt_list.capacity(),
                tiny.stmts.capacity()
            ),
            (0, 0, 0)
        );
        let boundary = AstArena::with_source_hint(128 * 1024);
        assert_eq!(
            (
                boundary.expr_list.capacity(),
                boundary.stmt_list.capacity(),
                boundary.stmts.capacity()
            ),
            (4_096, 4_096, 4_096)
        );
        let at_cap = AstArena::with_source_hint(256 * 1024);
        assert_eq!(
            (
                at_cap.expr_list.capacity(),
                at_cap.stmt_list.capacity(),
                at_cap.stmts.capacity()
            ),
            (8_192, 4_096, 4_096)
        );
        for source_len in [5_000_000, 100_000_000] {
            let large = AstArena::with_source_hint(source_len);
            assert_eq!(
                (
                    large.expr_list.capacity(),
                    large.stmt_list.capacity(),
                    large.stmts.capacity()
                ),
                (8_192, 4_096, 4_096)
            );
        }
    }

    #[test]
    fn projected_capacity_applies_bounded_margin_and_cap() {
        assert_eq!(
            projected_capacity(1_000, 10_000, 100_000, 50_000, MAX_EXPR_MARGIN),
            13_750
        );
        assert_eq!(
            projected_capacity(20_000, 10_000, 100_000, 500_000, MAX_EXPR_MARGIN),
            236_864
        );
        assert_eq!(
            projected_capacity(10_000, 10_000, 100_000, 50_000, MAX_EXPR_MARGIN),
            50_000
        );
        assert_eq!(
            projected_capacity(0, 10_000, 100_000, 50_000, MAX_EXPR_MARGIN),
            0
        );
        assert_eq!(
            projected_capacity(1_000, 0, 100_000, 50_000, MAX_EXPR_MARGIN),
            0
        );
        assert_eq!(
            projected_capacity(1_000, 100_000, 100_000, 50_000, MAX_EXPR_MARGIN),
            0
        );
    }

    #[test]
    fn large_function_and_pat_lists_quarter_grow() {
        use crate::parser::ast::{FunctionKind, LazyBits};
        let mut arena = AstArena::new();
        for _ in 0..10_000 {
            arena.push_function(FunctionAst {
                name: None,
                params: Range::EMPTY,
                body: Range::EMPTY,
                expr_body: ExprId::NONE,
                strict: false,
                is_async: false,
                is_generator: false,
                is_arrow: false,
                kind: FunctionKind::Declaration,
                span: Span::new(0, 0),
                mentions_arguments: false,
                mentions_new_target: false,
                mentions_super: false,
                has_direct_eval: false,
                has_var: false,
                lazy: LazyBits::default(),
                free_refs: Range::EMPTY,
            });
        }
        for _ in 0..28_000 {
            arena.push_pat(PatKind::Ident(crate::atom::Atom::INVALID), Span::new(0, 0));
        }
        assert!(arena.functions.capacity() < 16_384);
        assert!(arena.pats.capacity() < 49_152);
    }

    #[test]
    fn adaptive_projection_waits_for_one_eighth_then_projects_once() {
        let mut early = AstArena::with_source_hint(8_000_000);
        for _ in 0..32_768 {
            early.push_expr(ExprKind::Null, Span::new(0, 100_000));
        }
        early.push_expr(ExprKind::Null, Span::new(0, 100_000));
        assert_eq!(early.source_hint, 8_000_000);
        assert_eq!(early.stmts.capacity(), 4_096);
        assert!(early.exprs.capacity() >= 65_536);

        let mut arena = AstArena::with_source_hint(8_000_000);
        for _ in 0..4_000 {
            arena.push_stmt(StmtKind::Empty, Span::new(0, 1));
        }
        for _ in 0..8_000 {
            arena.expr_list.push(ExprId(0));
        }
        for _ in 0..3_000 {
            arena.stmt_list.push(StmtId(0));
        }
        for _ in 0..32_768 {
            arena.push_expr(ExprKind::Null, Span::new(0, 1_000_000));
        }
        arena.push_expr(ExprKind::Null, Span::new(0, 0));
        assert_eq!(arena.source_hint, 0);
        assert_eq!(arena.stmts.capacity(), 36_096);
        assert_eq!(arena.expr_list.capacity(), 80_384);
        assert_eq!(arena.stmt_list.capacity(), 33_000);
        assert_eq!(arena.exprs.capacity(), 299_008);
    }

    #[test]
    fn eval_direct_and_indirect_preserve_results_and_source_text() {
        let script = r#"
            const direct = (function () {
                let x = 20;
                const fn1 = eval("(function f1() { return x + 22; })");
                return [fn1(), fn1.toString()];
            })();
            const indirectEval = eval;
            const fn2 = indirectEval("(function f2() { return 7 * 6; })");
            [direct[0], direct[1], fn2(), fn2.toString()].join("|")
        "#;
        let out = crate::eval_fresh(script).expect("eval");
        assert_eq!(
            out,
            "42|function f1() { return x + 22; }|42|function f2() { return 7 * 6; }"
        );
    }
}

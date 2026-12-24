// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arena storage, pooled ranges, and UTF-16 literal string pool.

#![allow(private_interfaces)]

use std::{
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
};

use super::{
    ArrayElem, AstF64, ClassAst, ClassElementAst, ClassId, ExportSpecifier, Expr, ExprId, ExprKind,
    FnId, FunctionAst, ImportAttrAst, ImportSpecifier, ModuleItem, ModuleItemId, Pat, PatId,
    PatKind, PatProp, PropAst, PropId, Range, Stmt, StmtId, StmtKind, StrId, SwitchCase,
    TemplatePart, VarDeclarator,
};
use crate::atom::Atom;
use crate::error::Span;

#[derive(Debug)]
struct StrSpan {
    start: u32,
    len: u32,
}

/// UTF-16 literal string pool preserving lone surrogates.
#[derive(Debug)]
pub struct StringPool {
    strs: Vec<StrSpan>,
    utf16: Vec<u16>,
}

impl StringPool {
    fn new() -> Self {
        Self {
            strs: vec![StrSpan { start: 0, len: 0 }],
            utf16: Vec::new(),
        }
    }

    fn reserve(&mut self, strs: usize, units: usize) {
        self.strs.reserve(strs);
        self.utf16.reserve(units);
    }

    fn mark(&self) -> (usize, usize) {
        (self.strs.len(), self.utf16.len())
    }

    fn rewind(&mut self, mark: (usize, usize)) {
        self.strs.truncate(mark.0);
        self.utf16.truncate(mark.1);
    }

    /// Interns a slice of UTF-16 code units and returns its stable id.
    pub fn push_utf16(&mut self, units: &[u16]) -> StrId {
        if units.is_empty() {
            return StrId(0);
        }
        let start = self.utf16.len() as u32;
        self.utf16.extend_from_slice(units);
        let id = StrId(self.strs.len() as u32);
        self.strs.push(StrSpan {
            start,
            len: units.len() as u32,
        });
        id
    }

    /// Interns a UTF-8 string, widening to UTF-16.
    pub fn push_str(&mut self, text: &str) -> StrId {
        if text.is_empty() {
            return StrId(0);
        }
        if text.is_ascii() {
            let start = self.utf16.len() as u32;
            self.utf16.extend(text.bytes().map(u16::from));
            let id = StrId(self.strs.len() as u32);
            self.strs.push(StrSpan {
                start,
                len: text.len() as u32,
            });
            return id;
        }
        let mut units = Vec::with_capacity(text.len());
        for ch in text.chars() {
            let mut buf = [0u16; 2];
            units.extend_from_slice(ch.encode_utf16(&mut buf));
        }
        self.push_utf16(&units)
    }

    /// Returns the UTF-16 code units of `id`.
    #[inline]
    pub fn units(&self, id: StrId) -> &[u16] {
        let Some(span) = self.strs.get(id.0 as usize) else {
            return &[];
        };
        let start = span.start as usize;
        let end = start + span.len as usize;
        &self.utf16[start..end]
    }

    /// Returns the number of UTF-16 code units of `id`.
    #[inline]
    pub fn units_len(&self, id: StrId) -> usize {
        self.strs
            .get(id.0 as usize)
            .map_or(0, |span| span.len as usize)
    }

    /// The text of `id` as the name of a property, which keeps lone surrogates.
    pub(crate) fn name(&self, id: StrId) -> String {
        crate::names::from_units(self.units(id))
    }

    /// Converts `id` to a Rust string, replacing lone surrogates lossily.
    pub fn to_lossy_string(&self, id: StrId) -> String {
        String::from_utf16_lossy(self.units(id))
    }

    /// Compares `id` against an ASCII byte string.
    pub fn eq_ascii(&self, id: StrId, text: &str) -> bool {
        let units = self.units(id);
        if units.len() != text.len() {
            return false;
        }
        units
            .iter()
            .zip(text.bytes())
            .all(|(u, b)| *u == u16::from(b))
    }
}

/// Flat arena owning every parsed AST node and pooled list.
#[derive(Debug)]
pub struct AstArena {
    inner: ManuallyDrop<AstArenaInner>,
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
    pub pat_prop_list: Vec<PatProp>,
    pub import_spec_list: Vec<ImportSpecifier>,
    pub export_spec_list: Vec<ExportSpecifier>,
    pub import_attr_list: Vec<ImportAttrAst>,
    pub name_list: Vec<Atom>,
    pub strings: StringPool,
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

impl Drop for AstArena {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        // SAFETY: the inner fields are never moved out and drop once here.
        unsafe { ManuallyDrop::drop(&mut self.inner) };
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
    pat_prop_list: usize,
    import_spec_list: usize,
    export_spec_list: usize,
    import_attr_list: usize,
    name_list: usize,
    strings: (usize, usize),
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

const QUARTER_GROW_AT: usize = 128 * 1024;

/// Grows a large AST list by a quarter instead of doubling so huge scripts do not keep
/// half a vector unused or copy into a 2x block alongside the old one.
#[cold]
#[inline(never)]
fn grow_arena_list<T>(list: &mut Vec<T>) {
    let len = list.len();
    if len >= QUARTER_GROW_AT {
        list.reserve_exact(len / 4);
    } else {
        list.reserve(1);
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
            pat_prop_list: Vec::new(),
            import_spec_list: Vec::new(),
            export_spec_list: Vec::new(),
            import_attr_list: Vec::new(),
            name_list: Vec::new(),
            strings: StringPool::new(),
        };
        Self {
            inner: ManuallyDrop::new(inner),
        }
    }

    /// Creates an arena that has room for most of the tree of minified code. For other code it
    /// is too large, but memory that nothing writes to costs little until it is freed again.
    pub(crate) fn with_source_hint(source_len: usize) -> Self {
        let mut arena = Self::new();
        let hint = source_len.min(256 * 1024);
        if hint < 256 {
            return arena;
        }
        const MAX_EXPR_HINT: usize = 2 * 1024 * 1024;
        const MAX_LIST_HINT: usize = 512 * 1024;
        const MAX_STMT_HINT: usize = 256 * 1024;
        let list_hint = if source_len > 256 * 1024 {
            (source_len / 18).clamp(hint / 32, MAX_LIST_HINT)
        } else {
            hint / 32
        };
        let stmt_hint = if source_len > 256 * 1024 {
            (source_len / 64).clamp(hint / 32, MAX_STMT_HINT)
        } else {
            hint / 32
        };
        arena.expr_list.reserve(list_hint);
        arena.stmts.reserve(stmt_hint);
        arena.stmt_list.reserve(list_hint);
        arena.pats.reserve(hint / 48);
        arena.pat_list.reserve(hint / 96);
        arena.functions.reserve(hint / 192);
        arena.classes.reserve(hint / 1024);
        arena.class_elem_list.reserve(hint / 384);
        arena.props.reserve(hint / 224);
        arena.prop_list.reserve(hint / 224);
        arena.declarator_list.reserve(hint / 96);
        arena.array_elem_list.reserve(hint / 512);
        arena.strings.reserve(hint / 96, hint / 8);
        // Reserve `exprs` last so it sits at the heap tail and can grow in place
        // without being pinned by smaller AST lists allocated alongside it.
        arena
            .exprs
            .reserve((source_len / 9).clamp(hint / 5, MAX_EXPR_HINT));
        arena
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
        self.pat_prop_list.truncate(mark.pat_prop_list);
        self.import_spec_list.truncate(mark.import_spec_list);
        self.export_spec_list.truncate(mark.export_spec_list);
        self.import_attr_list.truncate(mark.import_attr_list);
        self.name_list.truncate(mark.name_list);
        self.strings.rewind(mark.strings);
    }

    #[inline]
    pub(crate) fn push_expr(&mut self, kind: ExprKind, span: Span) -> ExprId {
        if self.exprs.len() == self.exprs.capacity() {
            grow_arena_list(&mut self.exprs);
        }
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(Expr { kind, span });
        id
    }

    #[inline]
    pub(crate) fn push_stmt(&mut self, kind: StmtKind, span: Span) -> StmtId {
        if self.stmts.len() == self.stmts.capacity() {
            grow_arena_list(&mut self.stmts);
        }
        let id = StmtId(self.stmts.len() as u32);
        self.stmts.push(Stmt { kind, span });
        id
    }

    pub(crate) fn push_pat(&mut self, kind: PatKind, span: Span) -> PatId {
        let id = PatId(self.pats.len() as u32);
        self.pats.push(Pat { kind, span });
        id
    }

    pub(crate) fn push_function(&mut self, func: FunctionAst) -> FnId {
        let id = FnId(self.functions.len() as u32);
        self.functions.push(func);
        id
    }

    pub(crate) fn push_class(&mut self, class: ClassAst) -> ClassId {
        let id = ClassId(self.classes.len() as u32);
        self.classes.push(class);
        id
    }

    pub(crate) fn push_prop(&mut self, prop: PropAst) -> PropId {
        let id = PropId(self.props.len() as u32);
        self.props.push(prop);
        id
    }

    pub(crate) fn push_module_item(&mut self, item: ModuleItem) -> ModuleItemId {
        let id = ModuleItemId(self.module_items.len() as u32);
        self.module_items.push(item);
        id
    }

    pub(crate) fn intern_str(&mut self, text: &str) -> StrId {
        self.strings.push_str(text)
    }

    pub(crate) fn intern_units(&mut self, units: &[u16]) -> StrId {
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
        append_slice(&mut self.prop_list, items)
    }

    pub(crate) fn append_module_items(&mut self, items: &[ModuleItemId]) -> Range {
        append_slice(&mut self.module_item_list, items)
    }

    pub(crate) fn append_declarators(
        &mut self,
        items: impl IntoIterator<Item = VarDeclarator>,
    ) -> Range {
        append_owned(&mut self.declarator_list, items)
    }

    pub(crate) fn append_cases(&mut self, items: impl IntoIterator<Item = SwitchCase>) -> Range {
        append_owned(&mut self.case_list, items)
    }

    pub(crate) fn append_template_parts(
        &mut self,
        items: impl IntoIterator<Item = TemplatePart>,
    ) -> Range {
        append_owned(&mut self.template_list, items)
    }

    pub(crate) fn append_array_elems(
        &mut self,
        items: impl IntoIterator<Item = ArrayElem>,
    ) -> Range {
        append_owned(&mut self.array_elem_list, items)
    }

    pub(crate) fn append_pat_props(&mut self, items: impl IntoIterator<Item = PatProp>) -> Range {
        append_owned(&mut self.pat_prop_list, items)
    }

    pub(crate) fn append_class_elems(
        &mut self,
        items: impl IntoIterator<Item = ClassElementAst>,
    ) -> Range {
        append_owned(&mut self.class_elem_list, items)
    }

    pub(crate) fn append_import_specs(
        &mut self,
        items: impl IntoIterator<Item = ImportSpecifier>,
    ) -> Range {
        append_owned(&mut self.import_spec_list, items)
    }

    pub(crate) fn append_export_specs(
        &mut self,
        items: impl IntoIterator<Item = ExportSpecifier>,
    ) -> Range {
        append_owned(&mut self.export_spec_list, items)
    }

    pub(crate) fn append_import_attrs(
        &mut self,
        items: impl IntoIterator<Item = ImportAttrAst>,
    ) -> Range {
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
        self.push_expr(ExprKind::Number(AstF64::from_f64(value)), span)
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
        arena.exprs.reserve_exact(QUARTER_GROW_AT);
        for i in 0..QUARTER_GROW_AT {
            let id = arena.push_expr(ExprKind::Null, Span::new(i as u32, i as u32));
            assert_eq!(id.0, i as u32);
        }
        assert_eq!(arena.exprs.len(), QUARTER_GROW_AT);
        assert_eq!(arena.exprs.capacity(), QUARTER_GROW_AT);

        let mark = arena.mark();
        let id = arena.push_expr(ExprKind::Boolean(true), Span::new(1, 2));
        assert_eq!(id.0, QUARTER_GROW_AT as u32);
        assert_eq!(
            arena.exprs.capacity(),
            QUARTER_GROW_AT + QUARTER_GROW_AT / 4
        );
        assert!(matches!(arena.expr(id).kind, ExprKind::Boolean(true)));
        arena.rewind(mark);
        assert_eq!(arena.exprs.len(), QUARTER_GROW_AT);

        arena.stmts.reserve_exact(QUARTER_GROW_AT);
        for i in 0..QUARTER_GROW_AT {
            let sid = arena.push_stmt(StmtKind::Empty, Span::new(i as u32, i as u32));
            assert_eq!(sid.0, i as u32);
        }
        assert_eq!(arena.stmts.capacity(), QUARTER_GROW_AT);

        let sid = arena.push_stmt(StmtKind::Debugger, Span::new(3, 4));
        assert_eq!(sid.0, QUARTER_GROW_AT as u32);
        assert_eq!(
            arena.stmts.capacity(),
            QUARTER_GROW_AT + QUARTER_GROW_AT / 4
        );
        assert!(matches!(arena.stmt(sid).kind, StmtKind::Debugger));
    }

    #[test]
    fn source_hint_clamps_expr_reserve_for_small_large_and_huge_sources() {
        assert_eq!(AstArena::with_source_hint(100).exprs.capacity(), 0);
        assert_eq!(AstArena::with_source_hint(10_000).exprs.capacity(), 2_000);
        assert_eq!(
            AstArena::with_source_hint(350_000).exprs.capacity(),
            (256 * 1024) / 5
        );
        assert_eq!(
            AstArena::with_source_hint(9_000_000).exprs.capacity(),
            1_000_000
        );
        assert_eq!(
            AstArena::with_source_hint(100_000_000).exprs.capacity(),
            2 * 1024 * 1024
        );
    }

    #[test]
    fn source_hint_scales_stmt_and_list_reserves_only_above_256k() {
        let tiny = AstArena::with_source_hint(100);
        assert_eq!(
            (
                tiny.expr_list.capacity(),
                tiny.stmt_list.capacity(),
                tiny.stmts.capacity()
            ),
            (0, 0, 0)
        );
        let at_cap = AstArena::with_source_hint(256 * 1024);
        assert_eq!(
            (
                at_cap.expr_list.capacity(),
                at_cap.stmt_list.capacity(),
                at_cap.stmts.capacity()
            ),
            (8_192, 8_192, 8_192)
        );
        let large = AstArena::with_source_hint(5_000_000);
        assert_eq!(
            (
                large.expr_list.capacity(),
                large.stmt_list.capacity(),
                large.stmts.capacity()
            ),
            (5_000_000 / 18, 5_000_000 / 18, 5_000_000 / 64)
        );
        let huge = AstArena::with_source_hint(100_000_000);
        assert_eq!(
            (
                huge.expr_list.capacity(),
                huge.stmt_list.capacity(),
                huge.stmts.capacity()
            ),
            (512 * 1024, 512 * 1024, 256 * 1024)
        );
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

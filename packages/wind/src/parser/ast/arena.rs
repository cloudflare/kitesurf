// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


#![allow(private_interfaces)]


use super::{
    ArrayElem, ClassAst, ClassElementAst, ClassId, ExportSpecifier, Expr, ExprId, ExprKind, FnId,
    FunctionAst, ImportAttrAst, ImportSpecifier, ModuleItem, ModuleItemId, Pat, PatId, PatKind,
    PatProp, PropAst, PropId, Range, Stmt, StmtId, StmtKind, StrId, SwitchCase, TemplatePart,
    VarDeclarator,
};
use crate::error::Span;

/// Flat arena owning every parsed AST node and pooled list.
#[derive(Debug)]
pub struct AstArena {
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

/// Caps for an arena kept between parses, so one huge script cannot pin memory.
const RETAINED_MAX_BYTES: usize = 256 * 1024;
const RETAINED_MAX_NODES: usize = 4096;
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
            strings: StringPool::new(),
        };
        Self {
        }
    }

    pub(crate) fn with_source_hint(source_len: usize) -> Self {
        let mut arena = Self::new();
        }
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
            pat_prop_list: self.pat_prop_list.len(),
            import_spec_list: self.import_spec_list.len(),
            export_spec_list: self.export_spec_list.len(),
            import_attr_list: self.import_attr_list.len(),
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
        self.strings.rewind(mark.strings);
    }

    pub(crate) fn push_expr(&mut self, kind: ExprKind, span: Span) -> ExprId {
        let id = ExprId(self.exprs.len() as u32);
        self.exprs.push(Expr { kind, span });
        id
    }

    pub(crate) fn push_stmt(&mut self, kind: StmtKind, span: Span) -> StmtId {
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
        if self.classes.len() == self.classes.capacity() {
            grow_arena_list(&mut self.classes, FNS_QUARTER_AT);
        }
        let id = ClassId(self.classes.len() as u32);
        self.classes.push(class);
        id
    }

    pub(crate) fn push_prop(&mut self, prop: PropAst) -> PropId {
        if self.props.len() == self.props.capacity() {
            grow_arena_list(&mut self.props, FNS_QUARTER_AT);
        }
        let id = PropId(self.props.len() as u32);
        self.props.push(prop);
        id
    }

    pub(crate) fn push_module_item(&mut self, item: ModuleItem) -> ModuleItemId {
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

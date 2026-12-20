// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure ES module graph: static requests and attributes, Tarjan SCC linking,
//! ResolveExport, live bindings, and top-level await scheduling. Execution stays
//! behind [`ModuleHost`], so the graph never depends on the VM.
use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError};
use crate::parser::ast::{
    ArrayElem as Ae, AstArena, ClassId, ExportDecl as Ed, ExprId, ExprKind as Ek, ForHead as Fh,
    ForInit as Fi, ImportDecl, ImportSpecifier, MemberProp as Mp, ModuleExportName as Men,
    ModuleItem as Mi, PatId, PatKind as Pk, PatProp, Program, PropAst as Pa, Range, StmtId,
    StmtKind as Sk, StrId, TemplatePart as Tp,
};
use hashbrown::{HashMap, HashSet};
use rustc_hash::FxBuildHasher;
use std::collections::VecDeque;

type Res<T> = Result<T, JsError>;

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub struct ModuleId(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum ModuleStatus {
    #[default]
    New,
    Unlinked,
    Linking,
    Linked,
    Evaluating,
    EvaluatingAsync,
    Evaluated,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct ModuleRequest {
    pub specifier: String,
    pub mod_type: Option<String>,
}

pub type ImportEntry = (usize, ImportName, Atom);
pub type LocalExportEntry = (String, Atom);
pub type IndirectExportEntry = (String, usize, ImportName);
pub type ImportAttribute = (String, String);

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum ImportName {
    Named(String),
    Namespace,
}

#[derive(Clone, Debug, Default)]
pub struct ModuleStaticInfo {
    pub requests: Vec<ModuleRequest>,
    pub attributes: Vec<Vec<ImportAttribute>>,
    pub imports: Vec<ImportEntry>,
    pub local_exports: Vec<LocalExportEntry>,
    pub indirect_exports: Vec<IndirectExportEntry>,
    pub star_exports: Vec<usize>,
    pub has_tla: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum BindingName {
    Name(Atom),
    Namespace,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ResolvedBinding {
    pub module: ModuleId,
    pub binding: BindingName,
}

pub type LiveBindingTable = HashMap<Atom, ResolvedBinding, FxBuildHasher>;

#[derive(Debug, Default)]
pub struct CyclicModuleRecord {
    pub id: ModuleId,
    pub url: String,
    pub mod_type: Option<String>,
    pub status: ModuleStatus,
    pub info: ModuleStaticInfo,
    pub requested_modules: Vec<Option<ModuleId>>,
    pub live_bindings: LiveBindingTable,
    pub dfs_index: Option<u32>,
    pub dfs_ancestor_index: Option<u32>,
    pub cycle_root: Option<ModuleId>,
    pub async_module: bool,
    pub async_eval_order: Option<u32>,
    pub pending_async_deps: u32,
    pub async_parent_modules: Vec<ModuleId>,
    pub evaluation_error: Option<JsError>,
}

pub trait ModuleLoader {
    fn resolve(&mut self, g: &ModuleGraph, from: ModuleId, req: &ModuleRequest) -> Res<String>;
    fn load(&mut self, url: &str, mod_type: Option<&str>) -> Res<ModuleStaticInfo>;
}

pub trait ModuleHost {
    fn execute(&mut self, g: &ModuleGraph, m: ModuleId) -> Res<()>;
    fn execute_async(&mut self, g: &ModuleGraph, m: ModuleId);
}

enum ResolveFailure {
    Ambiguous,
}
type Seen = HashSet<(ModuleId, String), FxBuildHasher>;
type RawRes = Result<Option<ResolvedBinding>, ResolveFailure>;

fn syntax(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::SyntaxError, message)
}
fn internal(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}
fn rb(module: ModuleId, binding: BindingName) -> ResolvedBinding {
    ResolvedBinding { module, binding }
}
#[derive(Debug, Default)]
pub struct ModuleGraph {
    records: Vec<CyclicModuleRecord>,
    cache: HashMap<(String, Option<String>), ModuleId, FxBuildHasher>,
    next_async_order: u32,
}

impl ModuleGraph {
    pub fn record(&self, id: ModuleId) -> &CyclicModuleRecord {
        &self.records[id.0 as usize]
    }
    pub fn record_mut(&mut self, id: ModuleId) -> &mut CyclicModuleRecord {
        &mut self.records[id.0 as usize]
    }
    pub fn lookup_module(&self, url: &str, mod_type: Option<&str>) -> Option<ModuleId> {
        let key = (url.to_owned(), mod_type.map(str::to_owned));
        self.cache.get(&key).copied()
    }
    pub fn add_module(&mut self, url: &str, mt: Option<&str>, info: ModuleStaticInfo) -> ModuleId {
        let key = (url.to_owned(), mt.map(str::to_owned));
        if let Some(&id) = self.cache.get(&key) {
            return id;
        }
        let id = ModuleId(self.records.len() as u32);
        let requested_modules = vec![None; info.requests.len()];
        self.records.push(CyclicModuleRecord {
            id,
            url: key.0.clone(),
            mod_type: key.1.clone(),
            status: ModuleStatus::Unlinked,
            info,
            requested_modules,
            ..CyclicModuleRecord::default()
        });
        self.cache.insert(key, id);
        id
    }
    pub fn bind_request(&mut self, m: ModuleId, i: usize, target: ModuleId) -> Res<()> {
        let slot = self
            .record_mut(m)
            .requested_modules
            .get_mut(i)
            .ok_or_else(|| internal("Bad request index"))?;
        *slot = Some(target);
        Ok(())
    }
    pub fn prefetch(&mut self, entry: ModuleId, loader: &mut impl ModuleLoader) -> Res<()> {
        let mut queue = VecDeque::from([entry]);
        while let Some(module) = queue.pop_front() {
            let count = self.record(module).info.requests.len();
            for index in 0..count {
                if self.record(module).requested_modules[index].is_some() {
                    continue;
                }
                let request = self.record(module).info.requests[index].clone();
                let url = loader.resolve(&*self, module, &request)?;
                let key = (url, request.mod_type);
                let target = match self.cache.get(&key).copied() {
                    Some(id) => id,
                    None => {
                        let info = loader.load(&key.0, key.1.as_deref())?;
                        let id = self.add_module(&key.0, key.1.as_deref(), info);
                        queue.push_back(id);
                        id
                    }
                };
                self.bind_request(module, index, target)?;
            }
        }
        Ok(())
    }
    pub fn link(&mut self, entry: ModuleId) -> Res<()> {
        if self.record(entry).status >= ModuleStatus::Linking {
            return Ok(());
        }
        let mut stack = Vec::new();
        if let Err(error) = self.inner_link(entry, &mut stack, 0) {
            for id in stack {
                self.record_mut(id).status = ModuleStatus::Unlinked;
                self.record_mut(id).live_bindings.clear();
            }
            return Err(error);
        }
        Ok(())
    }
    fn inner_link(&mut self, m: ModuleId, stack: &mut Vec<ModuleId>, mut index: u32) -> Res<u32> {
        if self.record(m).status >= ModuleStatus::Linking {
            return Ok(index);
        }
        let module_index = index;
        let record = self.record_mut(m);
        record.status = ModuleStatus::Linking;
        record.dfs_index = Some(index);
        record.dfs_ancestor_index = Some(index);
        record.cycle_root = Some(m);
        index += 1;
        stack.push(m);
        let targets = self.record(m).requested_modules.clone();
        for target in targets {
            let required = target.ok_or_else(|| internal("Unloaded dependency"))?;
            index = self.inner_link(required, stack, index)?;
            let record = self.record(required);
            if record.status == ModuleStatus::Linking {
                let ancestor = record.dfs_ancestor_index.unwrap_or(u32::MAX);
                self.min_ancestor(m, ancestor);
            }
        }
        self.initialize_environment(m)?;
        if self.record(m).dfs_ancestor_index == Some(module_index) {
            self.complete_linking_cycle(m, stack)?;
        }
        Ok(index)
    }
    fn complete_linking_cycle(&mut self, m: ModuleId, st: &mut Vec<ModuleId>) -> Res<()> {
        while let Some(last) = st.pop() {
            let record = self.record_mut(last);
            record.status = ModuleStatus::Linked;
            record.cycle_root = Some(m);
            if last == m {
                return Ok(());
            }
        }
        Err(internal("Linking stack underflow"))
    }
    fn min_ancestor(&mut self, m: ModuleId, ancestor: u32) {
        let record = self.record_mut(m);
        let current = record.dfs_ancestor_index.unwrap_or(u32::MAX);
        record.dfs_ancestor_index = Some(current.min(ancestor));
    }
    fn initialize_environment(&mut self, m: ModuleId) -> Res<()> {
        let info = &self.record(m).info;
        for entry in &info.indirect_exports {
            self.require_export(m, &entry.0)?;
        }
        let mut table = HashMap::default();
        for entry in &info.imports {
            let imported = self
                .record(m)
                .target(entry.0)
                .ok_or_else(|| internal("Unbound import module request"))?;
            let binding = match &entry.1 {
                ImportName::Namespace => rb(imported, BindingName::Namespace),
                ImportName::Named(name) => self.require_export(imported, name)?,
            };
            table.insert(entry.2, binding);
        }
        self.record_mut(m).live_bindings = table;
        Ok(())
    }
    pub fn resolve_export(&self, m: ModuleId, name: &str) -> Res<Option<ResolvedBinding>> {
        let mut seen = Seen::default();
        match self.resolve_export_raw(m, name, &mut seen) {
            Ok(binding) => Ok(binding),
            Err(ResolveFailure::Ambiguous) => Err(syntax(format!("Ambiguous export '{name}'"))),
        }
    }
    fn require_export(&self, m: ModuleId, name: &str) -> Res<ResolvedBinding> {
        match self.resolve_export(m, name)? {
            Some(binding) => Ok(binding),
            None => Err(syntax(format!("Missing export '{name}'"))),
        }
    }
    fn resolve_export_raw(&self, m: ModuleId, name: &str, seen: &mut Seen) -> RawRes {
        if !seen.insert((m, name.to_owned())) {
            return Ok(None);
        }
        let record = self.record(m);
        let found = record
            .info
            .local_exports
            .iter()
            .find_map(|e| (e.0 == name).then_some(e.1));
        if let Some(local) = found {
            if let Some((request, import, _)) = record.info.imports.iter().find(|e| e.2 == local) {
                let Some(imported) = record.target(*request) else {
                    return Ok(None);
                };
                return match import {
                    ImportName::Namespace => Ok(Some(rb(imported, BindingName::Namespace))),
                    ImportName::Named(import) => self.resolve_export_raw(imported, import, seen),
                };
            }
            return Ok(Some(rb(m, BindingName::Name(local))));
        }
        for entry in &record.info.indirect_exports {
            if entry.0 != name {
                continue;
            }
            let Some(imported) = record.target(entry.1) else {
                return Ok(None);
            };
            return match &entry.2 {
                ImportName::Namespace => Ok(Some(rb(imported, BindingName::Namespace))),
                ImportName::Named(import) => self.resolve_export_raw(imported, import, seen),
            };
        }
        if name == "default" {
            return Ok(None);
        }
        let mut resolved: Option<ResolvedBinding> = None;
        for &request in &record.info.star_exports {
            let Some(imported) = record.target(request) else {
                continue;
            };
            match self.resolve_export_raw(imported, name, seen) {
                Err(ResolveFailure::Ambiguous) => return Err(ResolveFailure::Ambiguous),
                Ok(None) => continue,
                Ok(Some(binding)) if resolved.is_some_and(|star| star != binding) => {
                    return Err(ResolveFailure::Ambiguous);
                }
                Ok(Some(binding)) => resolved = Some(binding),
            }
        }
        Ok(resolved)
    }
    pub fn evaluate(&mut self, entry: ModuleId, host: &mut impl ModuleHost) -> Res<ModuleStatus> {
        match self.record(entry).status {
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated => {
                return self.finished_result(self.record(entry).cycle_root.unwrap_or(entry));
            }
            ModuleStatus::Linked => {}
            _ => return Err(internal("Module must be linked before evaluation")),
        }
        let mut stack = Vec::new();
        match self.inner_evaluate(entry, &mut stack, 0, host) {
            Ok(_) => self.finished_result(entry),
            Err(error) => {
                for id in stack {
                    self.mark_evaluated(id, Some(error.clone()));
                }
                Err(error)
            }
        }
    }
    fn mark_evaluated(&mut self, m: ModuleId, error: Option<JsError>) {
        let record = self.record_mut(m);
        record.status = ModuleStatus::Evaluated;
        record.async_module = false;
        record.evaluation_error = error;
    }
    fn finished_result(&self, root: ModuleId) -> Res<ModuleStatus> {
        let record = self.record(root);
        if let Some(error) = &record.evaluation_error {
            return Err(error.clone());
        }
        Ok(record.status)
    }
    fn inner_evaluate(
        &mut self,
        m: ModuleId,
        stack: &mut Vec<ModuleId>,
        mut index: u32,
        host: &mut impl ModuleHost,
    ) -> Res<u32> {
        let status = self.record(m).status;
        if status == ModuleStatus::Evaluating {
            return Ok(index);
        }
        if status >= ModuleStatus::EvaluatingAsync {
            return match self.record(m).evaluation_error.clone() {
                Some(error) => Err(error),
                None => Ok(index),
            };
        }
        if status != ModuleStatus::Linked {
            return Err(internal("InnerModuleEvaluation requires a linked module"));
        }
        let module_index = index;
        let record = self.record_mut(m);
        record.status = ModuleStatus::Evaluating;
        record.dfs_index = Some(index);
        record.dfs_ancestor_index = Some(index);
        record.pending_async_deps = 0;
        record.async_module = false;
        record.cycle_root = Some(m);
        index += 1;
        stack.push(m);
        let targets = self.record(m).requested_modules.clone();
        for target in targets {
            let required = target.ok_or_else(|| internal("Unloaded dependency"))?;
            index = self.inner_evaluate(required, stack, index, host)?;
            self.note_dependency(m, required)?;
        }
        let pending = self.record(m).pending_async_deps;
        if pending > 0 || self.record(m).info.has_tla {
            let order = self.next_async_order;
            self.next_async_order += 1;
            let record = self.record_mut(m);
            record.async_module = true;
            record.async_eval_order = Some(order);
            if pending == 0 {
                host.execute_async(self, m);
            }
        } else {
            host.execute(self, m)?;
        }
        if self.record(m).dfs_ancestor_index == Some(module_index) {
            self.complete_evaluation_cycle(m, stack);
        }
        Ok(index)
    }
    fn note_dependency(&mut self, m: ModuleId, required: ModuleId) -> Res<()> {
        let record = self.record(required);
        let (status, ancestor, async_module, root) = (
            record.status,
            record.dfs_ancestor_index.unwrap_or(u32::MAX),
            record.async_module,
            record.cycle_root.unwrap_or(required),
        );
        match status {
            ModuleStatus::Evaluating => {
                self.min_ancestor(m, ancestor);
                if async_module {
                    self.record_mut(m).pending_async_deps += 1;
                    self.record_mut(required).async_parent_modules.push(m);
                }
            }
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated => {
                let record = self.record(root);
                let (root_status, root_error) = (record.status, record.evaluation_error.clone());
                if let Some(error) = root_error {
                    return Err(error);
                }
                if root_status == ModuleStatus::EvaluatingAsync {
                    self.record_mut(m).pending_async_deps += 1;
                    self.record_mut(root).async_parent_modules.push(m);
                }
            }
            _ => return Err(internal("Unexpected dependency status during evaluation")),
        }
        Ok(())
    }
    fn complete_evaluation_cycle(&mut self, root: ModuleId, stack: &mut Vec<ModuleId>) {
        while let Some(last) = stack.pop() {
            let record = self.record_mut(last);
            record.cycle_root = Some(root);
            if record.async_module {
                record.status = ModuleStatus::EvaluatingAsync;
            } else {
                record.status = ModuleStatus::Evaluated;
            }
            if last == root {
                break;
            }
        }
    }
    pub fn async_module_fulfilled(&mut self, m: ModuleId, host: &mut impl ModuleHost) {
        if self.record(m).status != ModuleStatus::EvaluatingAsync {
            return;
        }
        self.mark_evaluated(m, None);
        let mut ready = Vec::new();
        self.gather_available_ancestors(m, &mut ready);
        ready.sort_by_key(|id| self.record(*id).async_eval_order.unwrap_or(u32::MAX));
        for next in ready {
            self.run_available_ancestor(next, host);
        }
    }
    fn run_available_ancestor(&mut self, m: ModuleId, host: &mut impl ModuleHost) {
        if self.record(m).status != ModuleStatus::EvaluatingAsync {
            return;
        }
        if self.record(m).info.has_tla {
            host.execute_async(self, m);
            return;
        }
        match host.execute(self, m) {
            Ok(()) => self.mark_evaluated(m, None),
            Err(error) => self.async_module_rejected(m, error),
        }
    }
    fn gather_available_ancestors(&mut self, start: ModuleId, ready: &mut Vec<ModuleId>) {
        let mut work = vec![start];
        while let Some(m) = work.pop() {
            for p in self.record(m).async_parent_modules.clone() {
                let root = self.record(p).cycle_root.unwrap_or(p);
                if ready.contains(&p)
                    || self.record(root).evaluation_error.is_some()
                    || self.record(p).status != ModuleStatus::EvaluatingAsync
                {
                    continue;
                }
                let record = self.record_mut(p);
                record.pending_async_deps = record.pending_async_deps.saturating_sub(1);
                if record.pending_async_deps != 0 {
                    continue;
                }
                let has_tla = record.info.has_tla;
                ready.push(p);
                if !has_tla {
                    work.push(p);
                }
            }
        }
    }
    pub fn async_module_rejected(&mut self, m: ModuleId, error: JsError) {
        let mut work = vec![m];
        while let Some(id) = work.pop() {
            if self.record(id).status != ModuleStatus::EvaluatingAsync {
                continue;
            }
            self.mark_evaluated(id, Some(error.clone()));
            let parents = self.record(id).async_parent_modules.clone();
            work.extend(parents);
        }
    }
}
impl CyclicModuleRecord {
    fn target(&self, request: usize) -> Option<ModuleId> {
        self.requested_modules
            .get(request)
            .and_then(|target| *target)
    }
}

pub fn extract_module_info(program: &Program, atoms: &mut AtomTable) -> Res<ModuleStaticInfo> {
    let info = ModuleStaticInfo {
        has_tla: contains_module_top_level_await(program),
        ..ModuleStaticInfo::default()
    };
    let mut ex = Extractor(&program.arena, atoms, info);
    for &item in program.module_items() {
        match &program.arena.module_items[item.0 as usize] {
            Mi::Stmt(_) => {}
            Mi::Import(decl) => ex.import_decl(decl)?,
            Mi::Export(decl) => ex.export_decl(decl)?,
        }
    }
    Ok(ex.2)
}

struct Extractor<'a>(&'a AstArena, &'a mut AtomTable, ModuleStaticInfo);

impl Extractor<'_> {
    fn request(&mut self, source: StrId, attrs: Range) -> Res<usize> {
        let a = self.0;
        let specifier = a.strings.to_lossy_string(source);
        let mut attributes: Vec<ImportAttribute> = Vec::new();
        let mut mod_type = None;
        for attr in a.import_attrs(attrs) {
            let key = self.export_name(attr.key)?;
            let value = a.strings.to_lossy_string(attr.value);
            if key == "type" {
                mod_type = Some(value.clone());
            }
            attributes.push((key, value));
        }
        let request = ModuleRequest {
            specifier,
            mod_type,
        };
        if let Some(index) = self.2.requests.iter().position(|item| item == &request) {
            return Ok(index);
        }
        let index = self.2.requests.len();
        self.2.requests.push(request);
        self.2.attributes.push(attributes);
        Ok(index)
    }
    fn import_decl(&mut self, decl: &ImportDecl) -> Res<()> {
        let a = self.0;
        let request = self.request(decl.source, decl.attrs)?;
        for spec in a.import_specs(decl.specifiers) {
            let (import_name, local) = match spec {
                ImportSpecifier::Default(local) => (ImportName::Named("default".into()), *local),
                ImportSpecifier::Namespace(local) => (ImportName::Namespace, *local),
                ImportSpecifier::Named { imported, local } => {
                    (ImportName::Named(self.export_name(*imported)?), *local)
                }
            };
            self.2.imports.push((request, import_name, local));
        }
        Ok(())
    }
    fn export_decl(&mut self, decl: &Ed) -> Res<()> {
        let a = self.0;
        match decl {
            Ed::Declaration(stmt) => self.declaration(*stmt),
            Ed::DefaultExpr(_) => self.default_export(None),
            Ed::DefaultFunction(f) => self.default_export(a.functions[f.0 as usize].name),
            Ed::DefaultClass(c) => self.default_export(a.classes[c.0 as usize].name),
            Ed::Named {
                specifiers,
                source,
                attrs,
            } => self.named_spec(*specifiers, *source, *attrs),
            Ed::All {
                exported,
                source,
                attrs,
            } => self.all_export(*exported, *source, *attrs),
        }
    }
    fn default_export(&mut self, name: Option<Atom>) -> Res<()> {
        let atom = name.unwrap_or_else(|| self.1.intern("*default*"));
        self.2.local_exports.push(("default".to_owned(), atom));
        Ok(())
    }
    fn declaration(&mut self, stmt: StmtId) -> Res<()> {
        let a = self.0;
        match &a.stmt(stmt).kind {
            Sk::VarDecl { decls, .. } => {
                for decl in a.declarators(*decls) {
                    let mut names = Vec::new();
                    pattern_names(a, decl.pat, &mut names);
                    for atom in names {
                        self.2.local_exports.push((self.atom_text(atom)?, atom));
                    }
                }
                Ok(())
            }
            Sk::FunctionDecl { func } => self.named(a.functions[func.0 as usize].name),
            Sk::ClassDecl { class } => self.named(a.classes[class.0 as usize].name),
            _ => Err(syntax("Invalid export declaration")),
        }
    }
    fn named(&mut self, name: Option<Atom>) -> Res<()> {
        let atom = name.ok_or_else(|| syntax("Exported declaration requires a name"))?;
        let text = self.atom_text(atom)?;
        self.2.local_exports.push((text, atom));
        Ok(())
    }
    fn named_spec(&mut self, specs: Range, source: Option<StrId>, at: Range) -> Res<()> {
        let a = self.0;
        let Some(source) = source else {
            for spec in a.export_specs(specs) {
                let Men::Ident(local) = spec.local else {
                    return Err(syntax("A string export name requires a 'from' clause"));
                };
                let export_name = self.export_name(spec.exported)?;
                self.2.local_exports.push((export_name, local));
            }
            return Ok(());
        };
        let request = self.request(source, at)?;
        for spec in a.export_specs(specs) {
            let import_name = ImportName::Named(self.export_name(spec.local)?);
            let export_name = self.export_name(spec.exported)?;
            let exports = &mut self.2.indirect_exports;
            exports.push((export_name, request, import_name));
        }
        Ok(())
    }
    fn all_export(&mut self, name: Option<Men>, source: StrId, at: Range) -> Res<()> {
        let request = self.request(source, at)?;
        match name {
            Some(name) => {
                let export_name = self.export_name(name)?;
                let exports = &mut self.2.indirect_exports;
                exports.push((export_name, request, ImportName::Namespace));
            }
            None => self.2.star_exports.push(request),
        }
        Ok(())
    }
    fn export_name(&self, name: Men) -> Res<String> {
        match name {
            Men::Ident(atom) => self.atom_text(atom),
            Men::String(id) => Ok(self.0.strings.to_lossy_string(id)),
        }
    }
    fn atom_text(&self, atom: Atom) -> Res<String> {
        match self.1.resolve(atom) {
            Some(text) => Ok(text.to_owned()),
            None => Err(internal("Unresolved module name atom")),
        }
    }
}

fn pattern_names(a: &AstArena, id: PatId, out: &mut Vec<Atom>) {
    match &a.pat(id).kind {
        Pk::Ident(atom) => out.push(*atom),
        Pk::Array { elems } => a
            .pat_items(*elems)
            .iter()
            .for_each(|&p| pattern_names(a, p, out)),
        Pk::Object { props } => a.pat_props(*props).iter().for_each(|p| match p {
            PatProp::KeyValue { value, .. } => pattern_names(a, *value, out),
            PatProp::Shorthand { name, .. } => out.push(*name),
            PatProp::Rest(rest) => pattern_names(a, *rest, out),
        }),
        Pk::Default { pat, .. } => pattern_names(a, *pat, out),
        Pk::Rest(rest) => pattern_names(a, *rest, out),
    }
}

pub fn contains_module_top_level_await(program: &Program) -> bool {
    let a = &program.arena;
    program
        .module_items()
        .iter()
        .any(|&id| match &a.module_items[id.0 as usize] {
            Mi::Stmt(stmt) => s(a, *stmt),
            Mi::Export(Ed::Declaration(stmt)) => s(a, *stmt),
            Mi::Export(Ed::DefaultExpr(expr)) => e(a, *expr),
            Mi::Export(Ed::DefaultClass(class)) => c(a, *class),
            _ => false,
        })
}
fn ss(a: &AstArena, range: Range) -> bool {
    a.stmt_items(range).iter().any(|&id| s(a, id))
}
fn es(a: &AstArena, range: Range) -> bool {
    a.expr_items(range).iter().any(|&id| e(a, id))
}
fn s(a: &AstArena, id: StmtId) -> bool {
    if id.is_none() {
        return false;
    }
    match &a.stmt(id).kind {
        Sk::Block { body } => ss(a, *body),
        Sk::Expr { expr } | Sk::Throw { arg: expr } | Sk::Return { arg: expr } => e(a, *expr),
        Sk::VarDecl { decls, .. } => d(a, *decls),
        Sk::If {
            test,
            consequent,
            alternate,
        } => e(a, *test) || s(a, *consequent) || s(a, *alternate),
        Sk::For {
            init,
            test,
            update,
            body,
        } => fi(a, init) || e(a, *test) || e(a, *update) || s(a, *body),
        Sk::ForIn { left, right, body } => fh(a, left) || e(a, *right) || s(a, *body),
        Sk::ForOf {
            left,
            right,
            body,
            is_await,
        } => *is_await || fh(a, left) || e(a, *right) || s(a, *body),
        Sk::While { test, body } => e(a, *test) || s(a, *body),
        Sk::DoWhile { body, test } => s(a, *body) || e(a, *test),
        Sk::Switch {
            discriminant,
            cases,
        } => {
            e(a, *discriminant)
                || a.cases(*cases)
                    .iter()
                    .any(|case| e(a, case.test) || ss(a, case.consequent))
        }
        Sk::Try {
            block,
            handler,
            finalizer,
        } => {
            s(a, *block)
                || handler.as_ref().is_some_and(|catch| s(a, catch.body))
                || s(a, *finalizer)
        }
        Sk::Labeled { body, .. } => s(a, *body),
        Sk::ClassDecl { class } => c(a, *class),
        _ => false,
    }
}
fn d(a: &AstArena, range: Range) -> bool {
    a.declarators(range).iter().any(|decl| e(a, decl.init))
}
fn fi(a: &AstArena, init: &Fi) -> bool {
    match init {
        Fi::None => false,
        Fi::Expr(expr) => e(a, *expr),
        Fi::Var(_, decls) => d(a, *decls),
    }
}
fn fh(a: &AstArena, head: &Fh) -> bool {
    match head {
        Fh::Var(_, decls) => d(a, *decls),
        Fh::Expr(expr) => e(a, *expr),
    }
}
fn e(a: &AstArena, id: ExprId) -> bool {
    if id.is_none() {
        return false;
    }
    match &a.expr(id).kind {
        Ek::Await { .. } => true,
        Ek::Array { elems } => a
            .array_elems(*elems)
            .iter()
            .any(|x| matches!(x, Ae::Expr(id) if e(a, *id))),
        Ek::Object { props } => a
            .prop_items(*props)
            .iter()
            .any(|&id| p(a, &a.props[id.0 as usize])),
        Ek::Template { parts } => t(a, *parts),
        Ek::TaggedTemplate { tag, parts } => e(a, *tag) || t(a, *parts),
        Ek::Class(class) => c(a, *class),
        Ek::Unary { arg, .. }
        | Ek::Update { arg, .. }
        | Ek::Spread { arg }
        | Ek::Yield { arg, .. }
        | Ek::Paren { inner: arg } => e(a, *arg),
        Ek::Binary { left, right, .. } | Ek::Logical { left, right, .. } => {
            e(a, *left) || e(a, *right)
        }
        Ek::Assign { target, value, .. } => e(a, *target) || e(a, *value),
        Ek::Conditional {
            test,
            consequent,
            alternate,
        } => e(a, *test) || e(a, *consequent) || e(a, *alternate),
        Ek::Sequence { items } => es(a, *items),
        Ek::Member {
            object, property, ..
        } => e(a, *object) || matches!(property, Mp::Expr(x) if e(a, *x)),
        Ek::Call { callee, args, .. } | Ek::New { callee, args } => e(a, *callee) || es(a, *args),
        Ek::ImportCall { args } => es(a, *args),
        _ => false,
    }
}
fn p(a: &AstArena, prop: &Pa) -> bool {
    match prop {
        Pa::Init { value, .. } => e(a, *value),
        Pa::Spread { arg } => e(a, *arg),
        _ => false,
    }
}
fn t(a: &AstArena, range: Range) -> bool {
    a.template_parts(range)
        .iter()
        .any(|x| matches!(x, Tp::Expr(x) if e(a, *x)))
}
fn c(a: &AstArena, id: ClassId) -> bool {
    e(a, a.classes[id.0 as usize].heritage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_module;
    type Src = (&'static str, Option<&'static str>, &'static str);
    fn info(src: &str, atoms: &mut AtomTable) -> ModuleStaticInfo {
        let p = parse_module(src, atoms).expect("parse");
        extract_module_info(&p, atoms).expect("extract")
    }
    fn src_of(s: &[Src], url: &str, mt: Option<&str>) -> &'static str {
        s.iter().find(|(u, m, _)| *u == url && *m == mt).unwrap().2
    }
    struct L(Vec<Src>, AtomTable, usize);
    impl ModuleLoader for L {
        fn resolve(&mut self, _: &ModuleGraph, _: ModuleId, r: &ModuleRequest) -> Res<String> {
            Ok(r.specifier.clone())
        }
        fn load(&mut self, url: &str, mt: Option<&str>) -> Res<ModuleStaticInfo> {
            self.2 += 1;
            Ok(info(src_of(&self.0, url, mt), &mut self.1))
        }
    }
    fn setup(src: Vec<Src>, entry: &str) -> (ModuleGraph, L, ModuleId) {
        let mut l = L(src, AtomTable::new(), 0);
        let mut g = ModuleGraph::default();
        let src = src_of(&l.0, entry, None);
        let id = g.add_module(entry, None, info(src, &mut l.1));
        g.prefetch(id, &mut l).unwrap();
        (g, l, id)
    }
    struct H(Vec<ModuleId>, Vec<ModuleId>);
    impl ModuleHost for H {
        fn execute(&mut self, _: &ModuleGraph, m: ModuleId) -> Res<()> {
            self.0.push(m);
            Ok(())
        }
        fn execute_async(&mut self, _: &ModuleGraph, m: ModuleId) {
            self.1.push(m);
        }
    }
    #[test]
    fn extracts_requests_attributes_and_separates_json_cache() {
        let mut atoms = AtomTable::new();
        let s = r#"import d,{a as b}from"a";import"j"with{type:"json"};export{b as c};export default d;"#;
        let m = info(s, &mut atoms);
        assert_eq!(m.requests.len(), 2);
        assert_eq!(m.requests[0].specifier, "a");
        assert_eq!(m.requests[1].mod_type.as_deref(), Some("json"));
        assert_eq!(m.attributes[1][0], ("type".to_owned(), "json".to_owned()));
        assert_eq!(m.imports.len(), 2);
        assert!(!m.has_tla);
        assert!(!info("async function f(){await 1;}", &mut atoms).has_tla);
        assert!(info("export default await 1;", &mut atoms).has_tla);
        let (mut g, l, entry) = setup(
            vec![
                (
                    "entry",
                    None,
                    r#"import a from"d";import b from"d"with{type:"json"};export{a,b};"#,
                ),
                ("d", None, "export default 1;"),
                ("d", Some("json"), "export default 2;"),
            ],
            "entry",
        );
        assert_eq!(l.2, 2);
        let js = g.lookup_module("d", None).unwrap();
        let json = g.lookup_module("d", Some("json")).unwrap();
        assert_ne!(js, json);
        g.link(entry).unwrap();
        let live = &g.record(entry).live_bindings;
        assert!(live.values().any(|b| b.module == js) && live.values().any(|b| b.module == json));
    }
    #[test]
    fn links_cycles_resolves_exports_and_rejects_bad_graphs() {
        let src = [
            ("a", None, r#"import{b}from"b";export const a=1;export{b};"#),
            ("b", None, r#"import{a}from"a";export const b=2;export{a};"#),
            ("x1", None, "export const x=1;"),
            ("x2", None, "export const x=2;"),
            ("star", None, r#"export*from"x1";export*from"x2";"#),
            ("bad", None, r#"import{x}from"star";"#),
            ("miss", None, r#"import{nope}from"x1";"#),
            ("cyc", None, r#"export*from"cyc";"#),
        ];
        let (mut g, _, a) = setup(src.to_vec(), "a");
        let b = g.lookup_module("b", None).unwrap();
        g.link(a).unwrap();
        assert_eq!(g.record(a).dfs_index, Some(0));
        assert_eq!(g.record(b).dfs_index, Some(1));
        assert_eq!(g.record(b).dfs_ancestor_index, Some(0));
        assert_eq!(g.resolve_export(a, "b").unwrap().unwrap().module, b);
        let local = g.record(a).info.imports[0].2;
        assert_eq!(g.record(a).live_bindings.get(&local).unwrap().module, b);
        let kind = crate::error::ErrorKind::SyntaxError;
        let (mut g, _, star) = setup(src.to_vec(), "star");
        g.link(star).unwrap();
        assert_eq!(g.resolve_export(star, "x").unwrap_err().kind, kind);
        let (mut g, _, bad) = setup(src.to_vec(), "bad");
        assert_eq!(g.link(bad).unwrap_err().kind, kind);
        let (mut g, _, miss) = setup(src.to_vec(), "miss");
        assert_eq!(g.link(miss).unwrap_err().kind, kind);
        let (mut g, _, cyc) = setup(src.to_vec(), "cyc");
        g.link(cyc).unwrap();
        assert!(g.resolve_export(cyc, "x").unwrap().is_none());
    }
    #[test]
    fn schedules_top_level_await_and_propagates_errors() {
        let src = [
            ("entry", None, r#"import"a";import"b";export const e=1;"#),
            ("a", None, "await 0;export const a=1;"),
            ("b", None, r#"import"c";export const b=2;"#),
            ("c", None, "await 0;export const c=3;"),
        ];
        let (mut g, _, entry) = setup(src.to_vec(), "entry");
        let a = g.lookup_module("a", None).unwrap();
        let b = g.lookup_module("b", None).unwrap();
        let c = g.lookup_module("c", None).unwrap();
        g.link(entry).unwrap();
        let mut h = H(Vec::new(), Vec::new());
        assert_eq!(
            g.evaluate(entry, &mut h).unwrap(),
            ModuleStatus::EvaluatingAsync
        );
        assert_eq!(h.1, vec![a, c]);
        assert_eq!(g.record(entry).pending_async_deps, 2);
        assert_eq!(g.record(b).pending_async_deps, 1);
        let o = |id| g.record(id).async_eval_order;
        assert!(o(a) < o(c) && o(c) < o(b) && o(b) < o(entry));
        g.async_module_fulfilled(a, &mut h);
        assert_eq!(g.record(entry).pending_async_deps, 1);
        g.async_module_fulfilled(c, &mut h);
        assert_eq!(h.0, vec![b, entry]);
        let r = g.evaluate(entry, &mut h);
        assert_eq!(r.unwrap(), ModuleStatus::Evaluated);
        let (mut g, _, e2) = setup(
            vec![("e2", None, r#"import"a2";"#), ("a2", None, "await 0;")],
            "e2",
        );
        let a2 = g.lookup_module("a2", None).unwrap();
        g.link(e2).unwrap();
        assert_eq!(
            g.evaluate(e2, &mut h).unwrap(),
            ModuleStatus::EvaluatingAsync
        );
        g.async_module_rejected(a2, internal("boom"));
        assert!(g.evaluate(e2, &mut h).is_err());
    }
}

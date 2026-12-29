// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure ES module graph: static requests and attributes, Tarjan SCC linking,
//! ResolveExport, live bindings, and top-level await scheduling. Execution stays
//! behind [`ModuleHost`], so the graph never depends on the VM.
use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError};
use crate::parser::ast::{
    AstArena, ExportDecl as Ed, ImportDecl, ImportSpecifier, ModuleExportName as Men,
    ModuleItem as Mi, PatId, PatKind as Pk, PatProp, Program, Range, StmtId, StmtKind as Sk, StrId,
};
use crate::value::Value;
use hashbrown::{HashMap, HashSet};
use rustc_hash::FxBuildHasher;
use core::cell::{Ref, RefCell};
use alloc::collections::VecDeque;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

mod resolve;

type Res<T> = Result<T, JsError>;

type EvalRes<T> = Result<T, EvaluationError>;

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
    pub defer: bool,
}

pub type ImportEntry = (usize, ImportName, Atom);
pub type LocalExportEntry = (String, Atom);
pub type IndirectExportEntry = (String, usize, ImportName);
pub type ImportAttribute = (String, String);
/// Resolved URL and import type, the module map key.
pub(crate) type ModuleKey = (String, Option<String>);

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum ImportName {
    Named(String),
    Namespace,
    DeferredNamespace,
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
    DeferredNamespace,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ResolvedBinding {
    pub module: ModuleId,
    pub binding: BindingName,
}

pub type LiveBindingTable = HashMap<Atom, ResolvedBinding, FxBuildHasher>;

/// The spec's [[EvaluationError]]: every later importer must reject with this same value.
/// `thrown` stays empty for engine failures that never became a JavaScript value.
#[derive(Clone, PartialEq, Debug)]
pub struct EvaluationError {
    pub error: JsError,
    pub thrown: Option<Value>,
}

impl From<JsError> for EvaluationError {
    fn from(error: JsError) -> Self {
        Self {
            error,
            thrown: None,
        }
    }
}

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
    pub evaluation_error: Option<EvaluationError>,
}

pub trait ModuleLoader {
    fn resolve(&mut self, g: &ModuleGraph, from: ModuleId, req: &ModuleRequest) -> Res<String>;
    fn load(&mut self, url: &str, mod_type: Option<&str>) -> Res<ModuleStaticInfo>;
}

pub trait ModuleHost {
    fn execute(&mut self, g: &ModuleGraph, m: ModuleId) -> Result<(), EvaluationError>;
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
fn type_error(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}
fn internal(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}
fn module_graph_overflow() -> JsError {
    JsError::new(
        ErrorKind::RangeError,
        "Module graph exceeds maximum number of modules",
    )
}
fn rb(module: ModuleId, binding: BindingName) -> ResolvedBinding {
    ResolvedBinding { module, binding }
}

#[derive(Debug, Default)]
struct GraphState {
    records: Vec<CyclicModuleRecord>,
    cache: HashMap<ModuleKey, ModuleId, FxBuildHasher>,
    next_async_order: u32,
    #[cfg(test)]
    max_id: Option<u32>,
}

#[derive(Debug, Default)]
pub struct ModuleGraph {
    state: RefCell<GraphState>,
}

impl ModuleGraph {
    pub fn record(&self, id: ModuleId) -> Ref<'_, CyclicModuleRecord> {
        Ref::map(self.state.borrow(), |state| &state.records[id.0 as usize])
    }
    pub fn lookup_module(&self, url: &str, mod_type: Option<&str>) -> Option<ModuleId> {
        let key = (url.to_owned(), mod_type.map(str::to_owned));
        self.state.borrow().cache.get(&key).copied()
    }
    pub fn add_module(&self, url: &str, mt: Option<&str>, info: ModuleStaticInfo) -> Res<ModuleId> {
        let mut state = self.state.borrow_mut();
        let key = (url.to_owned(), mt.map(str::to_owned));
        if let Some(&id) = state.cache.get(&key) {
            return Ok(id);
        }
        let raw = u32::try_from(state.records.len()).map_err(|_| module_graph_overflow())?;
        #[cfg(test)]
        if state.max_id.is_some_and(|max| raw > max) {
            return Err(module_graph_overflow());
        }
        let id = ModuleId(raw);
        let requested_modules = vec![None; info.requests.len()];
        state.records.push(CyclicModuleRecord {
            id,
            url: key.0.clone(),
            mod_type: key.1.clone(),
            status: ModuleStatus::Unlinked,
            info,
            requested_modules,
            ..CyclicModuleRecord::default()
        });
        state.cache.insert(key, id);
        Ok(id)
    }
    pub fn bind_request(&self, m: ModuleId, i: usize, target: ModuleId) -> Res<()> {
        let mut state = self.state.borrow_mut();
        let slot = state.records[m.0 as usize]
            .requested_modules
            .get_mut(i)
            .ok_or_else(|| internal("Bad request index"))?;
        *slot = Some(target);
        Ok(())
    }
    pub fn prefetch(&self, entry: ModuleId, loader: &mut impl ModuleLoader) -> Res<()> {
        let mut queue = VecDeque::from([entry]);
        while let Some(module) = queue.pop_front() {
            let count = self.record(module).info.requests.len();
            for index in 0..count {
                let request = {
                    let record = self.record(module);
                    if record.requested_modules[index].is_some() {
                        continue;
                    }
                    record.info.requests[index].clone()
                };
                let url = loader.resolve(self, module, &request)?;
                let key = (url, request.mod_type);
                let existing = self.state.borrow().cache.get(&key).copied();
                let target = match existing {
                    Some(id) => id,
                    None => {
                        let info = loader.load(&key.0, key.1.as_deref())?;
                        let id = self.add_module(&key.0, key.1.as_deref(), info)?;
                        queue.push_back(id);
                        id
                    }
                };
                self.bind_request(module, index, target)?;
            }
        }
        Ok(())
    }
    pub fn link(&self, entry: ModuleId) -> Res<()> {
        if self.record(entry).status >= ModuleStatus::Linking {
            return Ok(());
        }
        let mut stack = Vec::new();
        if let Err(error) = self.inner_link(entry, &mut stack, 0) {
            for id in stack {
                let mut state = self.state.borrow_mut();
                let record = &mut state.records[id.0 as usize];
                record.status = ModuleStatus::Unlinked;
                record.live_bindings.clear();
            }
            return Err(error);
        }
        Ok(())
    }
    fn inner_link(&self, entry: ModuleId, stack: &mut Vec<ModuleId>, mut index: u32) -> Res<u32> {
        if self.record(entry).status >= ModuleStatus::Linking {
            return Ok(index);
        }
        enum LinkTask {
            Call(ModuleId),
            Target(ModuleId, usize),
            AfterChild(ModuleId, ModuleId),
            Finish(ModuleId, u32),
        }
        let mut tasks = vec![LinkTask::Call(entry)];
        while let Some(task) = tasks.pop() {
            match task {
                LinkTask::Call(m) => {
                    if self.record(m).status >= ModuleStatus::Linking {
                        continue;
                    }
                    let module_index = index;
                    {
                        let mut state = self.state.borrow_mut();
                        let record = &mut state.records[m.0 as usize];
                        record.status = ModuleStatus::Linking;
                        record.dfs_index = Some(index);
                        record.dfs_ancestor_index = Some(index);
                        record.cycle_root = Some(m);
                    }
                    index += 1;
                    stack.push(m);
                    tasks.push(LinkTask::Finish(m, module_index));
                    tasks.push(LinkTask::Target(m, 0));
                }
                LinkTask::Target(m, i) => {
                    let Some(target) = self.record(m).requested_modules.get(i).copied() else {
                        continue;
                    };
                    let required = target.ok_or_else(|| internal("Unloaded dependency"))?;
                    tasks.push(LinkTask::Target(m, i + 1));
                    tasks.push(LinkTask::AfterChild(m, required));
                    tasks.push(LinkTask::Call(required));
                }
                LinkTask::AfterChild(parent, child) => {
                    let (status, ancestor) = {
                        let record = self.record(child);
                        (record.status, record.dfs_ancestor_index.unwrap_or(u32::MAX))
                    };
                    if status == ModuleStatus::Linking {
                        self.min_ancestor(parent, ancestor);
                    }
                }
                LinkTask::Finish(m, module_index) => {
                    self.initialize_environment(m)?;
                    if self.record(m).dfs_ancestor_index == Some(module_index) {
                        self.complete_linking_cycle(m, stack)?;
                    }
                }
            }
        }
        Ok(index)
    }
    fn complete_linking_cycle(&self, m: ModuleId, st: &mut Vec<ModuleId>) -> Res<()> {
        let mut state = self.state.borrow_mut();
        while let Some(last) = st.pop() {
            let record = &mut state.records[last.0 as usize];
            record.status = ModuleStatus::Linked;
            record.cycle_root = Some(m);
            if last == m {
                return Ok(());
            }
        }
        Err(internal("Linking stack underflow"))
    }
    fn min_ancestor(&self, m: ModuleId, ancestor: u32) {
        let mut state = self.state.borrow_mut();
        let record = &mut state.records[m.0 as usize];
        let current = record.dfs_ancestor_index.unwrap_or(u32::MAX);
        record.dfs_ancestor_index = Some(current.min(ancestor));
    }
    fn initialize_environment(&self, m: ModuleId) -> Res<()> {
        let (indirect, imports, targets) = {
            let record = self.record(m);
            (
                record.info.indirect_exports.clone(),
                record.info.imports.clone(),
                record.requested_modules.clone(),
            )
        };
        for entry in &indirect {
            self.require_export(m, &entry.0)?;
        }
        let mut table = HashMap::default();
        for entry in &imports {
            let imported = targets
                .get(entry.0)
                .and_then(|slot| *slot)
                .ok_or_else(|| internal("Unbound import module request"))?;
            let binding = match &entry.1 {
                ImportName::Namespace => rb(imported, BindingName::Namespace),
                ImportName::DeferredNamespace => rb(imported, BindingName::DeferredNamespace),
                ImportName::Named(name) => self.require_export(imported, name)?,
            };
            table.insert(entry.2, binding);
        }
        self.state.borrow_mut().records[m.0 as usize].live_bindings = table;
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
        resolve::resolve_export_raw(self, m, name, seen)
    }
    pub fn evaluate(&self, entry: ModuleId, host: &mut impl ModuleHost) -> EvalRes<ModuleStatus> {
        match self.record(entry).status {
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated => {
                return self.settled_status(entry);
            }
            ModuleStatus::Linked => {}
            _ => return Err(internal("Module must be linked before evaluation").into()),
        }
        let mut stack = Vec::new();
        match self.inner_evaluate(entry, &mut stack, 0, host) {
            Ok(_) => self.settled_status(entry),
            Err(error) => {
                for id in stack {
                    self.mark_evaluated(id, Some(error.clone()));
                }
                Err(error)
            }
        }
    }
    pub fn ensure_deferred(&self, m: ModuleId, host: &mut impl ModuleHost) -> EvalRes<()> {
        let status = self.record(m).status;
        if status == ModuleStatus::Evaluated {
            return self.settled_status(m).map(|_| ());
        }
        if status == ModuleStatus::Evaluating || status == ModuleStatus::EvaluatingAsync {
            return Err(type_error("Cannot access deferred module while evaluating").into());
        }
        if status != ModuleStatus::Linked {
            return Err(internal("Deferred module must be linked").into());
        }
        let mut seen = Vec::new();
        if !self.ready_for_sync(m, &mut seen) {
            return Err(type_error("Module cannot be evaluated synchronously").into());
        }
        self.evaluate(m, host).map(|_| ())
    }
    fn ready_for_sync(&self, m: ModuleId, seen: &mut Vec<ModuleId>) -> bool {
        let mut work = vec![m];
        while let Some(current) = work.pop() {
            if seen.contains(&current) {
                continue;
            }
            seen.push(current);
            let (status, cycle_root, has_tla, targets) = {
                let record = self.record(current);
                (
                    record.status,
                    record.cycle_root,
                    record.info.has_tla,
                    record.requested_modules.clone(),
                )
            };
            if let Some(root) = cycle_root
                && self.record(root).status == ModuleStatus::Evaluated
            {
                continue;
            }
            if status == ModuleStatus::Evaluated {
                continue;
            }
            if status == ModuleStatus::Evaluating || status == ModuleStatus::EvaluatingAsync {
                return false;
            }
            if status != ModuleStatus::Linked || has_tla {
                return false;
            }
            for required in targets.into_iter().flatten() {
                work.push(required);
            }
        }
        true
    }
    fn evaluation_list(&self, m: ModuleId) -> Res<Vec<ModuleId>> {
        let (targets, deferred) = {
            let record = self.record(m);
            let deferred: Vec<bool> = record.info.requests.iter().map(|r| r.defer).collect();
            (record.requested_modules.clone(), deferred)
        };
        let mut list = Vec::new();
        for (index, target) in targets.iter().enumerate() {
            let target = (*target).ok_or_else(|| internal("Unloaded dependency"))?;
            if deferred.get(index).copied().unwrap_or(false) {
                let mut extra = Vec::new();
                let mut seen = Vec::new();
                self.gather_async_transitive(target, &mut seen, &mut extra);
                for id in extra {
                    if !list.contains(&id) {
                        list.push(id);
                    }
                }
            } else if !list.contains(&target) {
                list.push(target);
            }
        }
        Ok(list)
    }
    fn gather_async_transitive(
        &self,
        m: ModuleId,
        seen: &mut Vec<ModuleId>,
        out: &mut Vec<ModuleId>,
    ) {
        let mut work = vec![m];
        while let Some(current) = work.pop() {
            if seen.contains(&current) {
                continue;
            }
            seen.push(current);
            let (status, cycle_root, has_tla, targets) = {
                let record = self.record(current);
                (
                    record.status,
                    record.cycle_root,
                    record.info.has_tla,
                    record.requested_modules.clone(),
                )
            };
            if status == ModuleStatus::Evaluating || status == ModuleStatus::Evaluated {
                continue;
            }
            if let Some(root) = cycle_root
                && self.record(root).status == ModuleStatus::Evaluated
            {
                continue;
            }
            if has_tla {
                if !out.contains(&current) {
                    out.push(current);
                }
                continue;
            }
            for required in targets.into_iter().flatten().rev() {
                work.push(required);
            }
        }
    }
    fn mark_evaluated(&self, m: ModuleId, error: Option<EvaluationError>) {
        let mut state = self.state.borrow_mut();
        let record = &mut state.records[m.0 as usize];
        record.status = ModuleStatus::Evaluated;
        record.async_module = false;
        record.evaluation_error = error;
    }
    /// Reads the outcome from the cycle root: a member that finished before its root threw
    /// has no error of its own, yet importing it must still fail.
    pub(crate) fn settled_status(&self, m: ModuleId) -> EvalRes<ModuleStatus> {
        let root = self.record(m).cycle_root.unwrap_or(m);
        let record = self.record(root);
        match &record.evaluation_error {
            Some(error) => Err(error.clone()),
            None => Ok(record.status),
        }
    }
    fn inner_evaluate(
        &self,
        entry: ModuleId,
        stack: &mut Vec<ModuleId>,
        mut index: u32,
        host: &mut impl ModuleHost,
    ) -> EvalRes<u32> {
        enum EvalTask {
            Call(ModuleId),
            Child(ModuleId, Vec<ModuleId>, usize),
            AfterChild(ModuleId, ModuleId),
            Finish(ModuleId, u32),
        }
        let mut tasks = vec![EvalTask::Call(entry)];
        while let Some(task) = tasks.pop() {
            match task {
                EvalTask::Call(m) => {
                    let status = self.record(m).status;
                    if status == ModuleStatus::Evaluating {
                        continue;
                    }
                    if status >= ModuleStatus::EvaluatingAsync {
                        if let Some(error) = self.record(m).evaluation_error.clone() {
                            return Err(error);
                        }
                        continue;
                    }
                    if status != ModuleStatus::Linked {
                        return Err(
                            internal("InnerModuleEvaluation requires a linked module").into()
                        );
                    }
                    let module_index = index;
                    {
                        let mut state = self.state.borrow_mut();
                        let record = &mut state.records[m.0 as usize];
                        record.status = ModuleStatus::Evaluating;
                        record.dfs_index = Some(index);
                        record.dfs_ancestor_index = Some(index);
                        record.pending_async_deps = 0;
                        record.async_module = false;
                        record.cycle_root = Some(m);
                    }
                    index += 1;
                    stack.push(m);
                    let evaluation_list = self.evaluation_list(m)?;
                    tasks.push(EvalTask::Finish(m, module_index));
                    tasks.push(EvalTask::Child(m, evaluation_list, 0));
                }
                EvalTask::Child(m, list, i) => {
                    let Some(&required) = list.get(i) else {
                        continue;
                    };
                    tasks.push(EvalTask::Child(m, list, i + 1));
                    tasks.push(EvalTask::AfterChild(m, required));
                    tasks.push(EvalTask::Call(required));
                }
                EvalTask::AfterChild(m, required) => {
                    self.note_dependency(m, required)?;
                }
                EvalTask::Finish(m, module_index) => {
                    let (pending, has_tla) = {
                        let record = self.record(m);
                        (record.pending_async_deps, record.info.has_tla)
                    };
                    if pending > 0 || has_tla {
                        let order = {
                            let mut state = self.state.borrow_mut();
                            let order = state.next_async_order;
                            state.next_async_order += 1;
                            let record = &mut state.records[m.0 as usize];
                            record.async_module = true;
                            record.async_eval_order = Some(order);
                            order
                        };
                        let _ = order;
                        if pending == 0 {
                            host.execute_async(self, m);
                        }
                    } else {
                        host.execute(self, m)?;
                    }
                    if self.record(m).dfs_ancestor_index == Some(module_index) {
                        self.complete_evaluation_cycle(m, stack);
                    }
                }
            }
        }
        Ok(index)
    }
    fn note_dependency(&self, m: ModuleId, required: ModuleId) -> EvalRes<()> {
        let mut state = self.state.borrow_mut();
        let (status, ancestor, async_module, root) = {
            let record = &state.records[required.0 as usize];
            (
                record.status,
                record.dfs_ancestor_index.unwrap_or(u32::MAX),
                record.async_module,
                record.cycle_root.unwrap_or(required),
            )
        };
        match status {
            ModuleStatus::Evaluating => {
                let record = &mut state.records[m.0 as usize];
                let current = record.dfs_ancestor_index.unwrap_or(u32::MAX);
                record.dfs_ancestor_index = Some(current.min(ancestor));
                if async_module {
                    record.pending_async_deps += 1;
                    state.records[required.0 as usize]
                        .async_parent_modules
                        .push(m);
                }
            }
            ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated => {
                let (root_status, root_error) = {
                    let record = &state.records[root.0 as usize];
                    (record.status, record.evaluation_error.clone())
                };
                if let Some(error) = root_error {
                    return Err(error);
                }
                if root_status == ModuleStatus::EvaluatingAsync {
                    state.records[m.0 as usize].pending_async_deps += 1;
                    state.records[root.0 as usize].async_parent_modules.push(m);
                }
            }
            _ => return Err(internal("Unexpected dependency status during evaluation").into()),
        }
        Ok(())
    }
    fn complete_evaluation_cycle(&self, root: ModuleId, stack: &mut Vec<ModuleId>) {
        let mut state = self.state.borrow_mut();
        while let Some(last) = stack.pop() {
            let record = &mut state.records[last.0 as usize];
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
    pub fn async_module_fulfilled(&self, m: ModuleId, host: &mut impl ModuleHost) {
        if self.record(m).status != ModuleStatus::EvaluatingAsync {
            return;
        }
        self.mark_evaluated(m, None);
        let mut ready = Vec::new();
        self.gather_available_ancestors(m, &mut ready);
        let mut keyed: Vec<(u32, u32)> = ready
            .iter()
            .enumerate()
            .map(|(index, id)| {
                (
                    self.record(*id).async_eval_order.unwrap_or(u32::MAX),
                    index as u32,
                )
            })
            .collect();
        crate::cold_sort::cold_sort_u32_pairs(&mut keyed);
        let mut ordered = Vec::with_capacity(ready.len());
        for &(_, index) in &keyed {
            ordered.push(ready[index as usize]);
        }
        for next in ordered {
            self.run_available_ancestor(next, host);
        }
    }
    fn run_available_ancestor(&self, m: ModuleId, host: &mut impl ModuleHost) {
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
    fn gather_available_ancestors(&self, start: ModuleId, ready: &mut Vec<ModuleId>) {
        let mut work = vec![start];
        while let Some(m) = work.pop() {
            let parents = self.record(m).async_parent_modules.clone();
            for p in parents {
                if ready.contains(&p) {
                    continue;
                }
                let (root_error, status) = {
                    let record = self.record(p);
                    let root = record.cycle_root.unwrap_or(p);
                    (self.record(root).evaluation_error.is_some(), record.status)
                };
                if root_error || status != ModuleStatus::EvaluatingAsync {
                    continue;
                }
                let (pending, has_tla) = {
                    let record = self.record(p);
                    (record.pending_async_deps, record.info.has_tla)
                };
                let pending = pending.saturating_sub(1);
                self.state.borrow_mut().records[p.0 as usize].pending_async_deps = pending;
                if pending != 0 {
                    continue;
                }
                ready.push(p);
                if !has_tla {
                    work.push(p);
                }
            }
        }
    }
    pub fn async_module_rejected(&self, m: ModuleId, error: EvaluationError) {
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
        has_tla: program.has_top_level_await,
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
    fn request(&mut self, source: StrId, attrs: Range, defer: bool) -> Res<usize> {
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
            defer,
        };
        if let Some(index) = self.2.requests.iter().position(|item| item == &request) {
            return Ok(index);
        }
        let index = self.2.requests.len();
        self.2.requests.push(request);
        self.2.attributes.push(attributes);
        Ok(index)
    }
    fn is_deferred(&self, decl: &ImportDecl) -> bool {
        self.0
            .import_specs(decl.specifiers)
            .iter()
            .any(deferred_specifier)
    }
    fn import_decl(&mut self, decl: &ImportDecl) -> Res<()> {
        let a = self.0;
        let defer = self.is_deferred(decl);
        let request = self.request(decl.source, decl.attrs, defer)?;
        for spec in a.import_specs(decl.specifiers) {
            let (import_name, local) = match spec {
                ImportSpecifier::Default(local) => (ImportName::Named("default".into()), *local),
                ImportSpecifier::Namespace(local) => (ImportName::Namespace, *local),
                ImportSpecifier::Named { local, .. } if deferred_specifier(spec) => {
                    (ImportName::DeferredNamespace, *local)
                }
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
        let request = self.request(source, at, false)?;
        for spec in a.export_specs(specs) {
            let import_name = ImportName::Named(self.export_name(spec.local)?);
            let export_name = self.export_name(spec.exported)?;
            let exports = &mut self.2.indirect_exports;
            exports.push((export_name, request, import_name));
        }
        Ok(())
    }
    fn all_export(&mut self, name: Option<Men>, source: StrId, at: Range) -> Res<()> {
        let request = self.request(source, at, false)?;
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

fn deferred_specifier(spec: &ImportSpecifier) -> bool {
    matches!(
        spec,
        ImportSpecifier::Named {
            imported: Men::String(id),
            ..
        } if id.is_none()
    )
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

#[cfg(test)]
mod tests;

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Imports, exports and bindings in the file of a module. Linking gives each binding a name that
//! depends on the page and the graph. The first names of a file are placeholders for them and for
//! `import.meta`, which linking fills in. So the file depends on nothing but its source.

use std::sync::Arc;

use rustc_hash::FxHashMap;

use crate::atom::{Atom, AtomTable};
use crate::error::JsError;
use crate::module::graph::{ImportAttribute, ImportName, ModuleRequest, ModuleStaticInfo};
use crate::module::rewrite::{
    CompiledModule, SourceChunks, collect_root_bindings, compile_source, rewrite_chunks,
};
use crate::module::runtime::IMMUTABLE_ASSIGN_HELPER;
use crate::value::ChunkId;
use crate::vm::Vm;

use super::carrier::StoredFile;
use super::format::{NO_NAME, Source, SourceHash};
use super::load::{Script, check_source, place_of};
use super::write::{WriteOptions, Writer, write};

/// Set for a binding that a `var` or a function declares.
const IS_VAR: u32 = 1 << 31;
/// These stand for an import that has no name.
const NAMESPACE: u32 = u32::MAX;
const DEFERRED_NAMESPACE: u32 = u32::MAX - 1;

const COMPLETE: &str = "the tables are as long as they say";

/// The modules that a module imports, and the attributes of each import.
type Requests = (Vec<ModuleRequest>, Vec<Vec<ImportAttribute>>);

/// The tables of a module that is not linked yet.
pub(super) struct Module {
    info: ModuleStaticInfo,
    /// The bindings of the module, each with whether it is a `var`.
    bindings: Vec<(Atom, bool)>,
    placeholders: Vec<Atom>,
}

/// A module and its file, for a `ModuleSourceLoader`.
#[derive(Clone, Debug)]
pub struct StoredModule {
    text: Arc<str>,
    hash: SourceHash,
    file: StoredFile,
}

impl StoredModule {
    /// # Safety
    /// As for `Vm::load_stored`.
    pub unsafe fn new(text: impl Into<Arc<str>>, hash: SourceHash, file: StoredFile) -> Self {
        Self {
            text: text.into(),
            hash,
            file,
        }
    }

    fn source(&self) -> Source<'_> {
        Source {
            text: &self.text,
            hash: self.hash,
            module: true,
        }
    }

    fn open(&self) -> Option<Script> {
        Script::open(self.file.clone(), Arc::clone(&self.text))
    }

    /// The imports of the module as they are in the source, which an embedder fetches before it
    /// starts the graph. `None` means that the file does not fit. The text has to be parsed then.
    pub fn requests(&self) -> Option<Vec<ModuleRequest>> {
        check_source(&self.source(), &self.file).ok()?;
        let script = self.open()?;
        let (requests, _) = script.requests(&mut script.module_words().into_iter());
        Some(requests)
    }

    /// The source, for an embedder that has to parse it after all.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Makes stubs for the chunks of the module, or compiles it if the file does not fit.
    pub(crate) fn load(self, vm: &mut Vm) -> Result<CompiledModule, JsError> {
        let fits = vm.takes_stored(&self.source(), &self.file);
        let Some(mut script) = fits.then(|| self.open()).flatten() else {
            return compile_source(vm, &self.text);
        };
        let Module { info, bindings, .. } = script.module(&mut vm.atoms);
        script.bindings = bindings;
        let roots = vm.add_roots(script, 2);
        let (link, body) = (roots[0], roots[1]);
        // As in `compile_source`.
        vm.chunks.hold(link);
        vm.chunks.hold(body);
        Ok((info, SourceChunks { link, body }, Vec::new()))
    }
}

/// The bindings of the stored module that `link` belongs to.
pub(crate) fn module_bindings(vm: &Vm, link: ChunkId) -> Option<Vec<(Atom, bool)>> {
    let (script, _) = place_of(vm, link)?;
    Some(vm.stored.script(script)?.bindings.clone())
}

/// Tells the stored module that `link` belongs to which names its bindings got. Returns whether
/// there is one.
pub(crate) fn link_module(
    vm: &mut Vm,
    link: ChunkId,
    names: &FxHashMap<Atom, Atom>,
    meta: Atom,
) -> bool {
    let place = place_of(vm, link);
    let Some(script) = place.and_then(|(script, _)| vm.stored.script_mut(script)) else {
        return false;
    };
    let bindings = script.bindings.iter().map(|(local, _)| names[local]);
    let linked: Vec<Atom> = bindings.chain([meta]).collect();
    script.link(&linked);
    true
}

/// In the test mode, writes a module and loads the result, see `round_trip`.
pub(crate) fn round_trip_module(vm: &mut Vm, text: &str) -> Option<CompiledModule> {
    if !vm.stored.round_trip {
        return None;
    }
    let source = Source {
        text,
        hash: [7; 32],
        module: true,
    };
    let options = WriteOptions {
        proposals: vm.proposals,
        only: None,
    };
    let file = StoredFile::from_bytes(write(&source, options).ok()?);
    assert_eq!(vm.check_stored(&source, &file), Ok(()));
    // SAFETY: `write` just returned this file.
    let module = unsafe { StoredModule::new(text, source.hash, file) };
    Some(module.load(vm).expect("the file fits"))
}

/// An atom that the code of the module cannot have.
fn new_atom(atoms: &mut AtomTable) -> Atom {
    let mut name = String::from("placeholder");
    loop {
        let before = atoms.len();
        let atom = atoms.intern(&name);
        if atoms.len() > before {
            return atom;
        }
        name = format!("{name} {before}");
    }
}

impl Module {
    /// Compiles a module and makes its code refer to placeholders. Only the writer calls this,
    /// from `compile_without_deferring`.
    pub(super) fn compile(vm: &mut Vm, text: &str) -> Result<(Self, SourceChunks), JsError> {
        let (info, chunks, immutable) = compile_source(vm, text)?;
        let bindings = collect_root_bindings(vm, chunks.link)?;
        let placeholders = (0..=bindings.len()).map(|_| new_atom(&mut vm.atoms));
        let placeholders: Vec<Atom> = placeholders.collect();
        let locals = bindings.iter().map(|&(local, _)| local);
        let names = locals.zip(placeholders.iter().copied()).collect();
        let meta = placeholders[bindings.len()];
        let helper = vm.atoms.intern(IMMUTABLE_ASSIGN_HELPER);
        rewrite_chunks(vm, chunks, &names, meta, &immutable, helper)?;
        let module = Self {
            info,
            bindings,
            placeholders,
        };
        Ok((module, chunks))
    }
}

impl Writer<'_> {
    fn text(&mut self, text: &str) -> u32 {
        let atom = self.atoms.intern(text);
        self.name(atom)
    }

    fn import_name(&mut self, name: &ImportName) -> u32 {
        match name {
            ImportName::Named(name) => self.text(name),
            ImportName::Namespace => NAMESPACE,
            ImportName::DeferredNamespace => DEFERRED_NAMESPACE,
        }
    }

    /// Writes the tables of a module. This has to come before all other names.
    pub(super) fn module(&mut self, module: &Module) {
        for &placeholder in &module.placeholders {
            self.placeholder(placeholder);
        }
        let ModuleStaticInfo {
            requests,
            attributes,
            imports,
            local_exports,
            indirect_exports,
            star_exports,
            has_tla,
        } = &module.info;
        let mut words = vec![requests.len() as u32];
        for (request, attributes) in requests.iter().zip(attributes) {
            let ModuleRequest {
                specifier,
                mod_type,
                defer,
            } = request;
            words.push(self.text(specifier));
            words.push(mod_type.as_ref().map_or(NO_NAME, |name| self.text(name)));
            words.push(u32::from(*defer) | (attributes.len() as u32) << 1);
            for (key, value) in attributes {
                words.extend([self.text(key), self.text(value)]);
            }
        }
        words.extend([
            u32::from(*has_tla),
            module.bindings.len() as u32,
            imports.len() as u32,
            local_exports.len() as u32,
            indirect_exports.len() as u32,
            star_exports.len() as u32,
        ]);
        for &(local, is_var) in &module.bindings {
            words.push(self.name(local) | if is_var { IS_VAR } else { 0 });
        }
        for (request, name, local) in imports {
            words.extend([*request as u32, self.import_name(name), self.name(*local)]);
        }
        for (name, local) in local_exports {
            words.extend([self.text(name), self.name(*local)]);
        }
        for (name, request, import) in indirect_exports {
            words.extend([self.text(name), *request as u32, self.import_name(import)]);
        }
        words.extend(star_exports.iter().map(|&request| request as u32));
        self.module = words;
    }
}

impl Script {
    /// Reads the tables that `Writer::module` wrote.
    fn module(&mut self, atoms: &mut AtomTable) -> Module {
        let words = self.module_words();
        let mut words = words.into_iter();
        let (requests, attributes) = self.requests(&mut words);
        let mut next = || words.next().expect(COMPLETE);
        let has_tla = next() != 0;
        let [bindings, imports, locals, indirect, stars] = core::array::from_fn(|_| next());
        let bindings = (0..bindings).map(|_| {
            let word = next();
            (self.atom(word & !IS_VAR, atoms), word & IS_VAR != 0)
        });
        let bindings = bindings.collect();
        let imports = (0..imports).map(|_| {
            let (request, name, local) = (next() as usize, next(), next());
            (request, self.import_name(name), self.atom(local, atoms))
        });
        let imports = imports.collect();
        let local_exports = (0..locals).map(|_| {
            let (name, local) = (next(), next());
            (self.text(name).to_owned(), self.atom(local, atoms))
        });
        let local_exports = local_exports.collect();
        let indirect_exports = (0..indirect).map(|_| {
            let (name, request, import) = (next(), next() as usize, next());
            let name = self.text(name).to_owned();
            (name, request, self.import_name(import))
        });
        let indirect_exports = indirect_exports.collect();
        let info = ModuleStaticInfo {
            requests,
            attributes,
            imports,
            local_exports,
            indirect_exports,
            star_exports: (0..stars).map(|_| next() as usize).collect(),
            has_tla,
        };
        Module {
            info,
            bindings,
            placeholders: Vec::new(),
        }
    }

    /// Reads the first table, which an embedder needs before the rest.
    fn requests(&self, words: &mut impl Iterator<Item = u32>) -> Requests {
        let mut next = || words.next().expect(COMPLETE);
        let requests = (0..next()).map(|_| {
            let (specifier, mod_type, bits) = (next(), next(), next());
            let request = ModuleRequest {
                specifier: self.text(specifier).to_owned(),
                mod_type: (mod_type != NO_NAME).then(|| self.text(mod_type).to_owned()),
                defer: bits & 1 != 0,
            };
            let mut text = || self.text(next()).to_owned();
            let attributes = (0..bits >> 1).map(|_| (text(), text())).collect();
            (request, attributes)
        });
        requests.unzip()
    }

    fn import_name(&self, name: u32) -> ImportName {
        match name {
            NAMESPACE => ImportName::Namespace,
            DEFERRED_NAMESPACE => ImportName::DeferredNamespace,
            name => ImportName::Named(self.text(name).to_owned()),
        }
    }
}

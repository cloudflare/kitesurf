// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Kitesurf embedder code cache over `wind::code_store` for compile-on-arrival scripts.

use std::cell::RefCell;
use std::collections::HashMap;

use wind::code_store::{
    CacheKey, CodeStore, CompiledBundle, compile_source_detached, load_bundle_into_vm,
    serialize_bundle,
};
use wind::error::JsError;
use wind::value::ChunkId;
use wind::vm::Vm;

/// Per-isolate cache of detached compiled scripts indexed by URL and source hash.
pub struct WindCodeCache {
    store: CodeStore,
    urls: HashMap<String, CacheKey>,
}
impl Default for WindCodeCache {
    fn default() -> Self {
        Self::new()
    }
}
impl WindCodeCache {
    pub fn new() -> Self {
        Self::with_budget_bytes(CodeStore::DEFAULT_BUDGET_BYTES)
    }
    pub fn with_budget_bytes(bytes: usize) -> Self {
        Self {
            store: CodeStore::new(bytes),
            urls: HashMap::new(),
        }
    }
    pub fn store(&self) -> &CodeStore {
        &self.store
    }
    /// Compiles `source` detached while its fetch is in flight and caches it for eval.
    pub fn prefetch_compile_script(
        &mut self,
        url: &str,
        source: &str,
        is_module: bool,
    ) -> Result<(), JsError> {
        let key = CacheKey::for_source(source, is_module);
        let known = self.urls.get(url) == Some(&key);
        if known && self.store.contains_key(&key) {
            return Ok(());
        }
        self.urls.insert(url.to_owned(), key);
        if self.store.contains_key(&key) {
            return Ok(());
        }
        let bundle = compile_source_detached(source, is_module)?;
        let bytes = serialize_bundle(&bundle);
        self.store.insert_bytes(key, bytes);
        Ok(())
    }
    /// Returns the cached bundle for `source`, compiling it only on a cache miss.
    pub fn take_or_compile(
        &mut self,
        source: &str,
        is_module: bool,
    ) -> Result<CompiledBundle, JsError> {
        self.store.get_or_compile(source, is_module)
    }
    /// Loads the cached or freshly compiled bundle for `source` into `vm`.
    pub fn load_or_compile_into_vm(
        &mut self,
        source: &str,
        is_module: bool,
        vm: &mut Vm,
    ) -> Result<ChunkId, JsError> {
        let bundle = self.take_or_compile(source, is_module)?;
        load_bundle_into_vm(&bundle, vm)
    }
}
thread_local! {
    static CODE_CACHE: RefCell<WindCodeCache> = RefCell::new(WindCodeCache::new());
}
/// Prefetches a detached compile of `source` into the isolate cache for `url`.
pub fn prefetch_compile_script(url: &str, source: &str, is_module: bool) -> Result<(), JsError> {
    CODE_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .prefetch_compile_script(url, source, is_module)
    })
}
/// Takes a cached or freshly compiled bundle from the isolate cache.
pub fn take_or_compile(source: &str, is_module: bool) -> Result<CompiledBundle, JsError> {
    CODE_CACHE.with(|cache| cache.borrow_mut().take_or_compile(source, is_module))
}
/// Loads a cached or freshly compiled bundle from the isolate cache into `vm`.
pub fn load_or_compile_into_vm(
    source: &str,
    is_module: bool,
    vm: &mut Vm,
) -> Result<ChunkId, JsError> {
    CODE_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .load_or_compile_into_vm(source, is_module, vm)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = "function add(a, b) { return a + b; } add(40, 2);";
    #[test]
    fn prefetch_then_load_reuses_the_cached_bundle() {
        let mut cache = WindCodeCache::new();
        let url = "https://example.test/app.js";
        let ok = cache.prefetch_compile_script(url, SOURCE, false);
        ok.expect("prefetch");
        let ok = cache.prefetch_compile_script(url, SOURCE, false);
        ok.expect("repeat prefetch");
        let mut vm = Vm::new();
        let chunk = cache.load_or_compile_into_vm(SOURCE, false, &mut vm);
        let chunk = chunk.expect("load");
        assert!(chunk.0.get() > 0);
        assert_eq!(cache.store().hits, 1);
        assert_eq!(cache.store().misses, 0);
        let bundle = cache.take_or_compile(SOURCE, false).expect("take");
        assert!(!bundle.chunks.is_empty());
        assert_eq!(cache.store().hits, 2);
    }
    #[test]
    fn thread_local_helpers_share_one_cache() {
        let url = "https://example.test/worker.js";
        let source = "let total = 0; for (let i = 1; i <= 4; i++) total += i; total;";
        prefetch_compile_script(url, source, false).expect("prefetch");
        let first = take_or_compile(source, false).expect("first");
        let second = take_or_compile(source, false).expect("second");
        assert_eq!(first.chunks.len(), second.chunks.len());
        let mut vm = Vm::new();
        let chunk = load_or_compile_into_vm(source, false, &mut vm).expect("load");
        assert!(chunk.0.get() > 0);
    }
}

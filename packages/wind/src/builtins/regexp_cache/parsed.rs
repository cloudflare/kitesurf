//! Per-instance cache of parsed RegExp literal IR closures, keyed by the instance seed
//! and bounded by entry count and UTF-16 unit length.

use crate::hash::{SeededBuildHasher, SeededHashMap, hash_u16s, seed};
    build: Box<dyn FnOnce() -> Result<regress::Regex, regress::Error>>,
    map: Option<SeededHashMap<(u64, u16), ParsedLiteral>>,
impl ParsedCache {
    const fn new() -> Self {
        Self {
            map: None,
            total_units: 0,
        }
    }

    fn clear(&mut self) {
        self.map = None;
        self.total_units = 0;
    }
}

    static PARSED_LITERALS: RefCell<ParsedCache> = const { RefCell::new(ParsedCache::new()) };
const INITIAL_SLOTS: usize = 16;
    build: Box<dyn FnOnce() -> Result<regress::Regex, regress::Error>>,
        let map = cache.map.get_or_insert_with(|| {
            SeededHashMap::with_capacity_and_hasher(INITIAL_SLOTS, SeededBuildHasher::default())
        });
        if map.len() >= MAX_ENTRIES
            || cache.total_units.saturating_add(units.len()) > MAX_TOTAL_UNITS
        {
            map.clear();
        let key = (hash_u16s(seed(), &units), flags.0);
        if let Some(old) = map.insert(key, entry) {
        cache.total_units = cache.total_units.saturating_add(len);
        let Some(map) = cache.map.as_mut() else {
        };
        map.retain(|_, entry| {
        if map.is_empty() {
            cache.clear();
            return;
        cache.total_units = map.values().map(|entry| entry.pattern.len()).sum();
/// Drops uncompiled literal parse trees so tests can isolate their cache state.
    PARSED_LITERALS.with_borrow_mut(ParsedCache::clear);
) -> Option<Box<dyn FnOnce() -> Result<regress::Regex, regress::Error>>> {
        let map = cache.map.as_mut()?;
        let key = (hash_u16s(seed(), pattern), flags.0);
        let matches = map
        let entry = map.remove(&key)?;

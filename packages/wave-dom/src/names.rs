//! Element and attribute names as small numbers. A page repeats a few hundred names over its
//! elements and attributes, and an atom takes 8 bytes on wasm32 where a number takes 4.

use markup5ever::LocalName;
use rustc_hash::FxHashMap;

use crate::element::NamespaceId;

const NS_SHIFT: u32 = 29;
const ID_MASK: u32 = (1 << NS_SHIFT) - 1;

/// A name in a [`NameTable`] together with its namespace. Two keys of one document are equal
/// exactly when the names and the namespaces are.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NameKey(u32);

impl NameKey {
    #[inline]
    pub fn ns(self) -> NamespaceId {
        NamespaceId::from_bits((self.0 >> NS_SHIFT) as u8)
    }

    fn index(self) -> usize {
        (self.0 & ID_MASK) as usize
    }

    fn new(id: u32, ns: NamespaceId) -> Self {
        Self(id | (ns as u32) << NS_SHIFT)
    }
}

/// The names of one document. Names are only added, so a key stays valid as long as the document.
#[derive(Debug, Default)]
pub struct NameTable {
    names: Vec<LocalName>,
    ids: FxHashMap<LocalName, u32>,
    /// The key `key` returned last, which saves a lookup for runs of one name.
    last: Option<NameKey>,
}

impl NameTable {
    /// The key of `name`, which joins the table if it is new.
    pub fn key(&mut self, name: &LocalName, ns: NamespaceId) -> NameKey {
        if let Some(last) = self.last {
            if last.ns() == ns && self.names[last.index()] == *name {
                return last;
            }
        }
        if let Some(&id) = self.ids.get(name) {
            let key = NameKey::new(id, ns);
            self.last = Some(key);
            return key;
        }
        let id = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
        assert!(id <= ID_MASK, "a document has more than 2^29 names");
        self.names.push(name.clone());
        self.ids.insert(name.clone(), id);
        let key = NameKey::new(id, ns);
        self.last = Some(key);
        key
    }

    /// The key of `name` if any element or attribute of this document ever had it.
    pub fn find(&self, name: &LocalName, ns: NamespaceId) -> Option<NameKey> {
        self.ids.get(name).map(|&id| NameKey::new(id, ns))
    }

    #[inline]
    pub fn name(&self, key: NameKey) -> &LocalName {
        &self.names[key.index()]
    }
}

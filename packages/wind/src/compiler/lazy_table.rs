use crate::small_map::{SmallMap, SmallSet};
use crate::error::{ErrorKind, JsError};
    pub(super) overflow: SmallMap<u32, LazyOverflow>,
fn too_many_private_scopes() -> JsError {
    JsError::new(ErrorKind::InternalError, "too many private scopes")
}

    pub(crate) fn push_privates(&mut self, privates: &[Atom]) -> Result<u16, JsError> {
            return Ok(0);
            return u16::try_from(self.privates.len()).map_err(|_| too_many_private_scopes());
        if self.privates.len() >= usize::from(u16::MAX) {
                return u16::try_from(pos + 1).map_err(|_| too_many_private_scopes());
            return Err(too_many_private_scopes());
        u16::try_from(self.privates.len()).map_err(|_| too_many_private_scopes())
            self.overflow = SmallMap::default();
            self.overflow = SmallMap::default();
        let mut seen_snaps: SmallSet<usize> = SmallSet::default();
        let mut seen_parents: SmallSet<usize> = SmallSet::default();
        let mut seen_scopes: SmallSet<usize> = SmallSet::default();
        let mut seen_snaps: SmallSet<usize> = SmallSet::default();
        let mut seen_parents: SmallSet<usize> = SmallSet::default();
        let mut seen_scopes: SmallSet<usize> = SmallSet::default();
    seen_parents: &mut SmallSet<usize>,
    seen_scopes: &mut SmallSet<usize>,
    seen_scopes: &mut SmallSet<usize>,
    seen_parents: &mut SmallSet<usize>,
    seen_scopes: &mut SmallSet<usize>,
            + parent.const_regs.capacity() * core::mem::size_of::<(u8, crate::value::Value)>();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_privates_dedupes_and_reports_overflow() {
        let mut store = LazyStore::default();
        assert_eq!(store.push_privates(&[]).expect("empty"), 0);
        assert_eq!(store.push_privates(&[Atom(1)]).expect("first"), 1);
        assert_eq!(store.push_privates(&[Atom(1)]).expect("same tail"), 1);
        assert_eq!(store.push_privates(&[Atom(2)]).expect("second"), 2);
        while store.privates.len() < usize::from(u16::MAX) {
            let atom = Atom(store.privates.len() as u32 + 3);
            store.privates.push(Box::from([atom]));
        }
        assert_eq!(store.push_privates(&[Atom(2)]).expect("existing"), 2);
        let error = store
            .push_privates(&[Atom(u32::MAX)])
            .expect_err("private scope overflow");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, "too many private scopes");
    }
}

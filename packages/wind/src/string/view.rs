use super::{JsStringData, STATIC_LATIN1, StringArena, ascii, invalid_string_length};
use crate::error::JsError;
            max_string_units: 0,
            #[cfg(test)]
            max_total_bytes: 0,
    fn try_stored(&mut self, id: StringId) -> Result<Stored<'_>, JsError> {
        let (root, offset, len) = self.try_resolve_flat(id)?;
            return Ok(Stored::Ascii(AsciiSlice(bytes)));
        stored.ok_or_else(invalid_string_length)
    #[inline(always)]
        let mut slot = None;
        if self
            .try_with_view_slow_dyn(id, wide, &mut |view| slot = Some(read(view)))
            .is_err()
        {
            slot = Some(read(TextView::Ascii(AsciiSlice(&[]))));
        }
        slot.expect("with_view_slow calls once")
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn try_with_view_slow_dyn(
        &mut self,
        id: StringId,
        wide: bool,
        read: &mut dyn FnMut(TextView<'_>),
    ) -> Result<(), JsError> {
        let bytes = match self.try_stored(id)? {
            Stored::Ascii(text) if !wide => {
                read(TextView::Ascii(text));
                return Ok(());
            }
            Stored::Utf16(units) => {
                read(TextView::Wide(units));
                return Ok(());
            }
                    read(TextView::Wide(&units[..len]));
                    return Ok(());
                read(TextView::Wide(&self.view.units));
                return Ok(());
            read(TextView::Wide(&units[..bytes.len()]));
            return Ok(());
        read(TextView::Wide(&self.view.units));
        Ok(())

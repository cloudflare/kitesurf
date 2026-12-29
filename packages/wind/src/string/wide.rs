use super::{JsStringData, MAX_STRING_UNITS, StringArena, invalid_string_length};
use crate::error::JsError;
fn try_narrow_latin1(units: &[u16]) -> Result<Vec<u8>, JsError> {
    Ok(units.iter().map(|&unit| unit as u8).collect())
}
fn try_into_boxed_u16(units: Cow<'_, [u16]>) -> Result<Box<[u16]>, JsError> {
    match units {
        Cow::Owned(vec) => Ok(vec.into_boxed_slice()),
        Cow::Borrowed(slice) => Ok(slice.to_vec().into_boxed_slice()),
    }
}
fn try_classify_units(units: Cow<'_, [u16]>) -> Result<UnitsBuild, JsError> {
    if units.len() > MAX_STRING_UNITS as usize {
        return Err(invalid_string_length());
    }
            Ok(UnitsBuild::Latin1(try_narrow_latin1(&units)?))
            Ok(UnitsBuild::Utf16(try_into_boxed_u16(units)?))
        return Ok(UnitsBuild::Latin1(try_narrow_latin1(&units)?));
        return Ok(UnitsBuild::Wide(WideBlocks::try_pack(
            &units, narrow_len, wide_len, num_blocks,
        )?));
    Ok(UnitsBuild::Utf16(try_into_boxed_u16(units)?))
    fn try_pack(
        units: &[u16],
        narrow_len: usize,
        wide_len: usize,
        num_blocks: usize,
    ) -> Result<Self, JsError> {
        Ok(Self {
        })
    pub(crate) fn try_to_vec(self) -> Result<Vec<u16>, JsError> {
        Ok(self.to_vec())
    }
        let len = self.len;
        let (mut start, mut end) = (0u32, len);
        while head && start < end && self.unit_at(start).is_some_and(&is_ws) {
        while tail && end > start && self.unit_at(end - 1).is_some_and(&is_ws) {
        (start != 0 || end != len).then_some((start, end))
    }
    pub fn try_intern_utf16(&mut self, units: &[u16]) -> Result<StringId, JsError> {
    }
    pub fn try_adopt_utf16(&mut self, units: Vec<u16>) -> Result<StringId, JsError> {
            return Ok(StringId::EMPTY);
        }
            return Ok(StringId(u32::from(units[0]) + 1));
    fn try_intern_long_utf16(&mut self, units: Cow<'_, [u16]>) -> Result<StringId, JsError> {
        let build = try_classify_units(units)?;
        Ok(self.finish_units(build))
            return self.try_adopt_utf16(units).unwrap_or(StringId::EMPTY);
    pub(super) fn try_flat_wide_or_utf16(
        &mut self,
        units: Vec<u16>,
    ) -> Result<JsStringData, JsError> {
        Ok(match try_classify_units(Cow::Owned(units))? {
        })

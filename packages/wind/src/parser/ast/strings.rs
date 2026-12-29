use crate::error::ErrorKind;
use crate::parser::PError;

fn too_long() -> PError {
    PError::new(ErrorKind::RangeError, "Invalid string length")
}
    if list.len().saturating_add(extra) > list.capacity() && list.len() >= min_len {
    pub(super) fn retained_bytes(&self) -> usize {
        self.strs.capacity() * core::mem::size_of::<StrSpan>()
            + self.ascii.capacity()
            + self.utf16.capacity() * core::mem::size_of::<u16>()
    }

    fn push_span(&mut self, start: u32, kind_len: u32) -> Result<StrId, PError> {
        if self.strs.len() >= u32::MAX as usize {
            return Err(too_long());
        }
        Ok(StrId(self.strs.len() as u32))
    pub fn push_utf16(&mut self, units: &[u16]) -> Result<StrId, PError> {
            return Ok(StrId(0));
        }
        if units.len() > STR_LEN_MASK as usize {
            return Err(too_long());
            let start = u32::try_from(self.ascii.len()).map_err(|_| too_long())?;
        let start = u32::try_from(self.utf16.len()).map_err(|_| too_long())?;
    pub fn push_str(&mut self, text: &str) -> Result<StrId, PError> {
            return Ok(StrId(0));
    pub(crate) fn push_source_ascii(
        &mut self,
        source: &str,
        start: usize,
        len: usize,
    ) -> Result<StrId, PError> {
            return Ok(StrId(0));
    pub(crate) fn push_ascii(&mut self, bytes: &[u8]) -> Result<StrId, PError> {
            return Ok(StrId(0));
        }
        if bytes.len() > STR_LEN_MASK as usize {
            return Err(too_long());
        let start = u32::try_from(self.ascii.len()).map_err(|_| too_long())?;

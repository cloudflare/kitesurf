use super::{Pending, Piece, StringArena, invalid_string_length};
use crate::error::JsError;
/// Longest template that is joined in one stack buffer before its single allocation.
const TEMPLATE_INLINE: usize = 64;

const FAILED_SENTINEL: u8 = u8::MAX - 1;
    Failed(usize),
    /// Creates a Latin-1 builder with fallible preallocation capped at `CHUNK_BYTES`.
    pub(crate) fn try_with_capacity(bytes: usize) -> Result<Self, JsError> {
        if bytes > super::MAX_STRING_UNITS as usize {
            return Err(invalid_string_length());
        }
        let out = if bytes > STAGING {
            Vec::with_capacity(bytes.min(CHUNK_BYTES))
        } else {
            Vec::new()
        };
        Ok(Self {
            buf: [0; STAGING],
            buf_len: 0,
            ascii: true,
            units: Units::Latin1(out),
            chunks: None,
        })
    }

    #[inline(always)]
    pub(crate) fn is_failed(&self) -> bool {
        self.buf_len == FAILED_SENTINEL
    }

    #[cold]
    #[inline(never)]
    fn mark_failed(&mut self) {
        let len = self.len();
        self.buf_len = FAILED_SENTINEL;
        self.chunks = None;
        self.units = Units::Failed(len);
    }

    #[inline(always)]
    fn check_ok(&mut self) -> Result<(), JsError> {
        if !self.is_failed() && self.len() <= super::MAX_STRING_UNITS as usize {
            return Ok(());
        }
        self.mark_failed();
        Err(invalid_string_length())
    }

    #[inline(always)]
        if self.is_failed() {
        }
            return Err(invalid_string_length());
        }
    }
    pub(crate) fn from_pooled(bytes: Vec<u8>) -> Self {
        debug_assert!(bytes.is_empty());
        Self {
            buf: [0; STAGING],
            buf_len: 0,
            ascii: true,
            units: Units::Latin1(bytes),
            chunks: None,
        }
    }

        if self.is_failed() || self.len().saturating_add(more) > super::MAX_STRING_UNITS as usize {
            Units::Latin1(bytes) => {
                    return true;
                }
                bytes.try_reserve(target - bytes.len()).is_ok()
            }
            Units::Utf16(units) => {
                let needed = units.len().saturating_add(more);
                if needed <= units.capacity() {
                    return true;
                }
                let target = needed.max(units.capacity().saturating_mul(2)).max(256);
                units.try_reserve(target - units.len()).is_ok()
            }
            Units::Failed(_) => false,
            Units::Failed(len) => *len,
            Units::Failed(_) => Text::Latin1(&[]),
            Text::Utf16(_) | Text::Wide(_) => {
                if self.buf_len < FAILED_SENTINEL {
                    self.widen_to_utf16(text.len());
                    self.mark_failed();
                    return;
                }
                let Units::Utf16(out) = &mut self.units else {
                    return;
                };
                match text {
                    Text::Utf16(units) => out.extend_from_slice(units),
                    Text::Wide(wide) => wide.append_to(out),
                    Text::Latin1(_) => {}
    /// Fallibly appends `text`, enforcing `MAX_STRING_UNITS` and widening-safe reservation.
    #[inline(always)]
    pub(crate) fn try_push_text(&mut self, text: Text<'_>) -> Result<(), JsError> {
        self.push_text(text);
        self.check_ok()
    }

        if self.is_failed() || self.buf_len == UTF16_SENTINEL {
            return;
        }
            self.mark_failed();
            return;
        }
        let tail = usize::from(self.buf_len);
    #[inline(always)]
    pub(crate) fn try_push_byte(&mut self, byte: u8) -> Result<(), JsError> {
        self.push_byte(byte);
        self.check_ok()
    }

        if self.is_failed() {
            return;
        }
            self.mark_failed();
            return;
        }
            Units::Failed(_) => {}
        if self.is_failed() {
            self.mark_failed();
        if self.is_failed() {
            return;
        }
            self.mark_failed();
            return;
        }
    }

            self.ascii = false;
        }
        self.buf_len = 0;
                self.ascii = false;
            }
        while let Some((chunk, tail)) = rest.split_first_chunk::<STAGING>() {
            chunks::flush_block_64(&mut self.chunks, out, chunk);
                self.ascii = false;
            }
            self.ascii = false;
        }
    /// Copies `[start..self.len())` onto the end of the builder without exponential rope walks.
    fn try_repeat_from(&mut self, start: usize) -> Result<(), JsError> {
        let end = self.len();
        let count = end.saturating_sub(start);
        if count == 0 {
            return Ok(());
        }
        self.check_total(count)?;
        if let Units::Utf16(out) = &mut self.units {
            out.extend_from_within(start..end);
            return Ok(());
        }
        let tail = usize::from(self.buf_len);
        if let Units::Latin1(out) = &mut self.units {
            if self.chunks.is_none() && out.is_empty() && end + count <= STAGING {
                self.buf.copy_within(start..end, end);
                self.buf_len = (end + count) as u8;
                return Ok(());
            }
            if tail > 0 {
                chunks::push_latin1_grow(&mut self.chunks, out, &self.buf[..tail]);
                self.buf_len = 0;
            }
            if self.chunks.is_none() && end + count <= CHUNK_BYTES {
                out.extend_from_within(start..end);
                return Ok(());
            }
        }
        let mut cursor = start;
        let mut scratch = [0u8; 4096];
        while cursor < end {
            let take = (end - cursor).min(scratch.len());
            self.copy_latin1_window(cursor, &mut scratch[..take]);
            let Units::Latin1(out) = &mut self.units else {
                unreachable!();
            };
            chunks::push_latin1_grow(&mut self.chunks, out, &scratch[..take]);
            cursor += take;
        }
        Ok(())
    }

    fn copy_latin1_window(&self, mut pos: usize, dst: &mut [u8]) {
        let Units::Latin1(cur) = &self.units else {
            return;
        };
        let mut written = 0usize;
        if let Some(state) = self.chunks.as_deref() {
            let mut base = 0usize;
            for chunk in &state.chunks {
                let next = base + chunk.len();
                if pos < next {
                    let off = pos - base;
                    let take = (chunk.len() - off).min(dst.len() - written);
                    dst[written..written + take].copy_from_slice(&chunk[off..off + take]);
                    written += take;
                    pos += take;
                    if written == dst.len() {
                        return;
                    }
                }
                base = next;
            }
        }
        let prefix = self.chunks.as_deref().map_or(0, |s| s.prefix);
        if written < dst.len() && pos >= prefix {
            let off = pos - prefix;
            let take = cur.len().saturating_sub(off).min(dst.len() - written);
            dst[written..written + take].copy_from_slice(&cur[off..off + take]);
        }
    }

    fn push_rope(&mut self, strings: &StringArena, id: StringId) -> Result<(), JsError> {
        self.check_total(strings.len(id) as usize)?;
        let mut pending: SmallVec<[Piece; 32]> = smallvec![Piece::Text(id)];
        while let Some(piece) = pending.pop() {
            let current = match piece {
                Piece::Text(current) => current,
                Piece::Repeat(start) => {
                    self.try_repeat_from(start)?;
                    continue;
                }
            };
            match strings.pending_of(current) {
                Pending::Rope(left, right) if left == right => {
                    pending.push(Piece::Repeat(self.len()));
                    pending.push(Piece::Text(left));
                }
                Pending::Rope(left, right) => {
                    pending.push(Piece::Text(right));
                    pending.push(Piece::Text(left));
                }
                Pending::Slice => {
                    for chunk in strings.chunk_iter(current, 0, strings.len(current)) {
                        self.try_push_text(chunk)?;
                    }
                }
                Pending::None => {
                    if let Some(text) = strings.text(current) {
                        self.try_push_text(text)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Fallibly appends `id`, deduplicating doubled rope halves via `Piece::Repeat`.
    pub(crate) fn try_push_string(
        &mut self,
        strings: &StringArena,
        id: StringId,
    ) -> Result<(), JsError> {
        self.push_string(strings, id);
        self.check_ok()
    }

            None => {
                for chunk in strings.chunk_iter(id, from, from.saturating_add(len)) {
                    if self.is_failed() {
                        return;
                    }
                    self.push_text(chunk);
                }
            }
        }
    }

    /// Fallibly appends the result of `ToString` when primitive, enforcing `MAX_STRING_UNITS`.
    pub(crate) fn try_push_primitive(
        &mut self,
        strings: &StringArena,
        value: Value,
    ) -> Result<bool, JsError> {
        if !self.push_primitive(strings, value) {
            return Ok(false);
        self.check_ok()?;
        Ok(true)
            Units::Failed(_) => {}
    #[optimize(size)]
        mut self,
        strings: &mut StringArena,
        if self.is_failed() || self.len() > strings.max_string_units() as usize {
        }
        if self.chunks.is_some() || !matches!(self.units, Units::Latin1(_)) {
        }
        let Units::Latin1(mut out) = core::mem::replace(&mut self.units, Units::Latin1(Vec::new()))
        else {
            unreachable!();
        };
        let tail = usize::from(self.buf_len);
        if tail > 0 {
            out.extend_from_slice(&self.buf[..tail]);
        }
        if out.len() > 4096 {
            self.units = Units::Latin1(out);
            self.buf_len = 0;
        }
        let id = if self.ascii {
            strings.intern_known_ascii(&out)
        } else {
            strings.intern_latin1(&out)
        };
        out.clear();
    }

    /// Fallibly finalizes the builder, enforcing `MAX_STRING_UNITS` and fallible tail flushes.
    pub(crate) fn try_finish(mut self, strings: &mut StringArena) -> Result<StringId, JsError> {
        if self.is_failed() || self.len() > strings.max_string_units() as usize {
            return Err(invalid_string_length());
        }
            Units::Utf16(units) => return strings.try_adopt_utf16(units),
            Units::Failed(_) => return Err(invalid_string_length()),
            return Ok(if self.ascii {
            });
            return Ok(chunks::finish_latin1_chunks(
                strings, state, out, self.ascii,
            ));
            return Ok(strings.adopt_latin1(out));
        Ok(if out.len() <= SHORT {
        })
    }

    pub(crate) fn finish(self, strings: &mut StringArena) -> StringId {
        self.try_finish(strings).unwrap_or(StringId::EMPTY)
        chunks::with_primitive_text(value, |text| self.intern_known_ascii(text))
            .filter(|&len| len <= self.max_string_units())
            return Err(invalid_string_length());
    /// Joins the parts of a template directly in an inline buffer when all parts are short
    /// ASCII or integers, falling back to `TextBuilder` otherwise.
        let mut bytes = [0u8; TEMPLATE_INLINE];
        if len > SHORT {
        }
    #[optimize(size)]

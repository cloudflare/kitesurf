use crate::error::JsError;
    #[inline]
            let end = begin + (len as usize).min(size - begin);
            begin..end
            JsStringData::Utf16 { units, .. } => Some(Text::Utf16(units)),
            JsStringData::Slice { .. } | JsStringData::Rope { .. } => self.data_text_cold(data),
        }
    }

    #[cold]
    #[inline(never)]
    fn data_text_cold<'a>(&'a self, data: &'a JsStringData) -> Option<Text<'a>> {
        match data {
            _ => None,
    /// Whether `id` must be flattened before `text` returns its characters.
    #[inline]
    pub(crate) fn needs_flatten(&self, id: StringId) -> bool {
        match self.get(id) {
            Some(JsStringData::Rope { .. }) => true,
            Some(JsStringData::Slice { parent, .. }) if parent.is_gc_managed() => {
                self.text(*parent).is_none()
            }
            _ => false,
        }
    }

        let should_flatten = match self.get(id) {
            Some(JsStringData::Rope { .. }) => true,
            Some(JsStringData::Slice { parent, .. }) => {
                parent.is_gc_managed() && self.is_ascii(id) && self.len(id) as usize <= SHORT
            }
            _ => false,
        };
        if should_flatten {
            let _ = self.flatten_rope(id);
        }
        if matches!(self.get(id), Some(JsStringData::Rope { .. })) {
        }
    }

    #[inline]
        if self.needs_flatten(id) {
            let _ = self.flatten_rope(id);
        }
    /// Reads `id` in place, returning a `RangeError` when its rope cannot be flattened.
    #[inline]
    pub(crate) fn try_read(&mut self, id: StringId) -> Result<Text<'_>, JsError> {
        if self.needs_flatten(id) {
            self.flatten_rope(id)?;
        }
        self.text(id).ok_or_else(super::invalid_string_length)
    }

    pub(crate) fn read_pair(&mut self, left: StringId, right: StringId) -> (Text<'_>, Text<'_>) {
        if self.needs_flatten(left) {
            let _ = self.flatten_rope(left);
        }
        if self.needs_flatten(right) {
            let _ = self.flatten_rope(right);
        }
        let a = self.text(left).unwrap_or(Text::EMPTY);
        let b = self.text(right).unwrap_or(Text::EMPTY);
        (a, b)
    }

    /// Reads two strings in place, returning a `RangeError` if either cannot be flattened.
    pub(crate) fn try_read_pair(
        &mut self,
        left: StringId,
        right: StringId,
    ) -> Result<(Text<'_>, Text<'_>), JsError> {
        if self.needs_flatten(left) {
            self.flatten_rope(left)?;
        }
        if self.needs_flatten(right) {
            self.flatten_rope(right)?;
        }
        let a = self.text(left).ok_or_else(super::invalid_string_length)?;
        let b = self.text(right).ok_or_else(super::invalid_string_length)?;
        Ok((a, b))
    }

    #[cold]
    #[inline(never)]
    fn flatten_rope(&mut self, id: StringId) -> Result<(), JsError> {
        self.try_flatten(id)
    }

    /// Streams the leaves of `id` inside `[start, end)` without flattening a rope.
    pub(crate) fn chunk_iter(&self, id: StringId, start: u32, end: u32) -> ChunkIter<'_> {
        ChunkIter::new(self, id, start, end, false)
    }

    /// Visits leaf chunks in order. With `dedup`, equal rope halves are visited once.
    pub(crate) fn for_each_chunk<R>(
        &self,
        id: StringId,
        dedup: bool,
        mut visit: impl FnMut(Text<'_>) -> ControlFlow<R>,
    ) -> ControlFlow<R> {
            if let ControlFlow::Break(value) = visit(text) {
                return ControlFlow::Break(value);
            }
        ControlFlow::Continue(())
    /// Runs `read` on the string as Rust text, reporting the `RangeError` when a rope cannot
    /// be materialized.
    pub(crate) fn try_with_text<T>(
        &self,
        id: StringId,
        read: impl FnOnce(&str) -> T,
    ) -> Result<T, JsError> {
        match self.ascii_text(id) {
            Some(text) => Ok(read(text)),
            None => Ok(read(&self.try_to_rust_string_lossy(id)?)),
        }
    }

    #[optimize(size)]
        self.try_take_parse_text(id)
            .unwrap_or_else(|_| TakenText::Owned(self.name_text(id)))
    }

    /// Extracts `id` for parsing, reporting the `RangeError` when a rope cannot be flattened
    /// or copied.
    pub(crate) fn try_take_parse_text(&mut self, id: StringId) -> Result<TakenText, JsError> {
            return Ok(TakenText::Static(Self::static_str(id)));
            return Ok(taken);
            return Ok(TakenText::Owned(names::from_units(
                &self.try_code_units(id)?,
            )));
        let (root, offset, len) = self.try_resolve_flat(id)?;
            return Ok(TakenText::Static(&text[begin..end]));
        if let Some(taken) = self.take_ascii_slice(root, offset as usize, len as usize) {
            return Ok(taken);
        }
        Ok(TakenText::Owned(self.try_to_rust_string_lossy(id)?))
    #[optimize(size)]
    #[optimize(size)]
    #[inline]
            _ => self.same_text_rope(left, right),
    #[cold]
    #[inline(never)]
    fn same_text_rope(&self, left: StringId, right: StringId) -> bool {
        let mut lc = ChunkCursor::new(self, left, 0, self.len(left));
        let mut rc = ChunkCursor::new(self, right, 0, self.len(right));
        lc.eq_units(&mut rc)
    }

            _ => {
                let mut lc = ChunkCursor::new(self, left, 0, self.len(left));
                let mut rc = ChunkCursor::new(self, right, 0, self.len(right));
                lc.cmp_units(&mut rc)
            }
    #[optimize(size)]
    pub(super) fn try_latin1_bytes(&self, id: StringId) -> Result<Option<Vec<u8>>, JsError> {
            return Ok(None);
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(self.len(id) as usize).is_err() {
            return Err(super::invalid_string_length());
        }
        if !self.push_latin1_into(id, &mut out) {
            return Ok(None);
        }
        Ok(Some(out))
    }

    pub(super) fn latin1_bytes(&self, id: StringId) -> Option<Vec<u8>> {
        self.try_latin1_bytes(id).ok().flatten()
    }
}

/// Streams rope leaves inside a code-unit range without flattening the rope.
pub(crate) struct ChunkIter<'a> {
    arena: &'a StringArena,
    stack: SmallVec<[(StringId, u32, u32); 32]>,
    dedup: bool,
}

impl<'a> ChunkIter<'a> {
    fn new(arena: &'a StringArena, id: StringId, start: u32, end: u32, dedup: bool) -> Self {
        let mut stack = SmallVec::new();
        stack.push((id, start, end));
        Self {
            arena,
            stack,
            dedup,
        }
    }
}

impl<'a> Iterator for ChunkIter<'a> {
    type Item = Text<'a>;

    fn next(&mut self) -> Option<Text<'a>> {
        let arena = self.arena;
        loop {
            let (id, from, to) = self.stack.pop()?;
            let len = arena.len(id);
            let start = from.min(len);
            let end = to.min(len);
            if start >= end {
                continue;
            }
            if let Some(text) = arena.text(id) {
                return Some(text.part(start, end - start));
            }
            match arena.get(id) {
                Some(JsStringData::Rope { left, right, .. }) => {
                    let split = arena.len(*left);
                    if self.dedup && left == right && start == 0 && end == len {
                        self.stack.push((*left, 0, split));
                        continue;
                    }
                    if end > split {
                        self.stack
                            .push((*right, start.saturating_sub(split), end - split));
                    }
                    if start < split {
                        self.stack.push((*left, start, end.min(split)));
                    }
                }
                Some(JsStringData::Slice {
                    parent,
                    start: base,
                    ..
                }) => {
                    self.stack.push((
                        *parent,
                        base.saturating_add(start),
                        base.saturating_add(end),
                    ));
                }
                _ => {}
            }
        }
    }
}

/// Reads code units from a chunk stream, one leaf at a time.
pub(crate) struct ChunkCursor<'a> {
    iter: ChunkIter<'a>,
    chunk: Option<Text<'a>>,
    at: usize,
}

impl<'a> ChunkCursor<'a> {
    pub(crate) fn new(arena: &'a StringArena, id: StringId, start: u32, end: u32) -> Self {
        Self {
            iter: arena.chunk_iter(id, start, end),
            chunk: None,
            at: 0,
        }
    }

    #[optimize(size)]
    pub(crate) fn next_unit(&mut self) -> Option<u16> {
        loop {
            let text = match self.chunk {
                Some(text) => text,
                None => {
                    self.chunk = self.iter.next();
                    self.at = 0;
                    self.chunk?
                }
            };
            if self.at >= text.len() {
                self.chunk = None;
                continue;
            }
            let unit = match text {
                Text::Latin1(bytes) => u16::from(bytes[self.at]),
                Text::Utf16(units) => units[self.at],
                Text::Wide(wide) => wide.unit_at(self.at as u32)?,
            };
            self.at += 1;
            if self.at >= text.len() {
                self.chunk = None;
            }
            return Some(unit);
        }
    }
    fn peek_chunk(&mut self) -> Option<Text<'a>> {
        while self.chunk.is_none() {
            let next = self.iter.next()?;
            if next.len() > 0 {
                self.chunk = Some(next);
                self.at = 0;
            }
        }
        let text = self.chunk?;
        Some(text.part(self.at as u32, (text.len() - self.at) as u32))
    }

    fn advance(&mut self, count: usize) {
        self.at += count;
        if self.chunk.is_some_and(|text| self.at >= text.len()) {
            self.chunk = None;
            self.at = 0;
        }
    }

    fn next_chunk_pair(&mut self, other: &mut Self) -> (Option<Text<'a>>, Option<Text<'a>>) {
        while self.chunk.is_none()
            && other.chunk.is_none()
            && let (Some(&a), Some(&b)) = (self.iter.stack.last(), other.iter.stack.last())
            && a == b
        {
            self.iter.stack.pop();
            other.iter.stack.pop();
        }
        (self.peek_chunk(), other.peek_chunk())
    }

    pub(crate) fn eq_units(&mut self, other: &mut Self) -> bool {
        self.cmp_units(other) == Ordering::Equal
    }

    pub(crate) fn cmp_units(&mut self, other: &mut Self) -> Ordering {
        loop {
            match self.next_chunk_pair(other) {
                (Some(a), Some(b)) => {
                    let take = a.len().min(b.len());
                    let ord = a.part(0, take as u32).compare(b.part(0, take as u32));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    self.advance(take);
                    other.advance(take);
                }
                (Some(_), None) => return Ordering::Greater,
                (None, Some(_)) => return Ordering::Less,
                (None, None) => return Ordering::Equal,
            }

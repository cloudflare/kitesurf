const DIGITS2: &[u8; 200] = b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";
use super::stringify::{DirectResult, FastError, write_escaped};
use super::{Ctx, short_ascii_clean};
use crate::string::{
    MAX_STRING_UNITS, StringArena, copy_slice_no_bulk, copy_up_to_8, invalid_string_length,
};
use crate::vm::Vm;
pub(super) fn json_output_limit_error() -> crate::error::JsError {
    invalid_string_length()
}
pub(crate) struct JsonBuf {
    flushed: usize,
    limit: usize,
    failed: bool,
            flushed: 0,
            limit: MAX_STRING_UNITS as usize,
            failed: false,
    pub(crate) fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        }
        self
    }

    pub(crate) fn check_js(&self) -> Result<(), crate::error::JsError> {
        }
    }

    pub(super) fn check(&self) -> Result<(), super::stringify::FastError> {
    }

    #[inline(always)]
    pub(super) fn is_failed(&self) -> bool {
        self.failed
    }

    pub(super) fn finish_direct(
        self,
        vm: &mut Vm,
        result: Result<bool, FastError>,
    ) -> Result<DirectResult, crate::error::JsError> {
        match result {
            Ok(true) => {
                self.check_js()?;
                let (id, scratch) = self.finish(&mut vm.heap.strings);
                vm.return_json_buf(scratch);
                Ok(DirectResult::Value(id))
            }
            Ok(false) => {
                if let Some(buf) = self.into_reusable_buf() {
                    vm.return_json_buf(buf);
                }
                Ok(DirectResult::Omitted)
            }
            Err(FastError::Fallback) => {
                if let Some(buf) = self.into_reusable_buf() {
                    vm.return_json_buf(buf);
                }
                Ok(DirectResult::Fallback)
            }
            Err(FastError::Error(error)) => {
                if let Some(buf) = self.into_reusable_buf() {
                    vm.return_json_buf(buf);
                }
                Err(error)
            }
        }
    }

        (!self.failed && self.wide.is_none() && self.chunks.is_none()).then_some(self.cur)
        if self.failed || self.is_wide() || need > CHUNK_BYTES {
        let remaining = self.limit.saturating_sub(self.flushed);
        if self.pos.saturating_add(need) > remaining {
            return None;
        }
    pub(crate) fn push_ascii_byte(&mut self, byte: u8) {
    pub(crate) fn push_ascii(&mut self, bytes: &[u8]) {
    #[optimize(size)]
    pub(crate) fn push_utf8(&mut self, text: &str) {
        if self.failed {
            return;
        }
        if text.is_ascii() {
            self.push_ascii(text.as_bytes());
            return;
        }
        for character in text.chars() {
            if self.failed {
                return;
            }
            let mut buffer = [0u16; 2];
            let units = character.encode_utf16(&mut buffer);
            self.push_utf16(units);
        }
    }

    #[inline]
    fn reserve_wide(&mut self, extra: usize) -> Option<&mut Vec<u16>> {
        if self.failed {
            return None;
        }
        let wide = self.wide.as_mut()?;
        let Some(needed) = wide.len().checked_add(extra) else {
            self.fail();
            return None;
        };
        if needed > self.limit {
            self.fail();
            return None;
        }
        if needed > wide.capacity() && wide.try_reserve(extra).is_err() {
            self.fail();
            return None;
        }
        self.wide.as_mut()
    }

        if self.failed {
            return;
        }
        if self.wide.is_some() {
            if let Some(wide) = self.reserve_wide(units.len()) {
                wide.extend_from_slice(units);
            }
    fn fail(&mut self) {
        self.failed = true;
        self.cur.clear();
        self.pos = 0;
        self.chunks = None;
        self.wide = None;
    }

    #[cold]
    #[inline(never)]
        if self.pos == 0 || self.failed {
            return;
        }
        let Some(total) = self.flushed.checked_add(self.pos) else {
            self.fail();
            return;
        };
        if total > self.limit {
            self.fail();
        let remaining = self.limit - total;
        let next_len = CHUNK_BYTES.min(remaining);
        let mut fresh = Vec::new();
        if fresh.try_reserve_exact(next_len).is_err() {
            self.fail();
            return;
        }
        fresh.resize(next_len, 0);
        self.flushed += self.pos;
        if self.failed {
            return;
        }
        let Some(needed) = self.pos.checked_add(extra) else {
            self.fail();
            return;
        };
        let limit = self.limit.saturating_sub(self.flushed);
        if needed > limit {
            self.fail();
            return;
        }
            .clamp(256, CHUNK_BYTES)
            .min(limit);
            if target > self.cur.capacity()
                && self.cur.try_reserve_exact(target - self.cur.len()).is_err()
            {
                self.fail();
                return;
    // Flushes a full chunk and grows the buffer, so every slow path shares one copy.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn slow_room(&mut self, need: usize) -> bool {
        if self.failed {
            return false;
        }
        if self.pos >= CHUNK_BYTES {
            self.flush_chunk();
            if self.failed {
                return false;
            }
        }
        let room = CHUNK_BYTES - self.pos;
        let want = need.min(room);
        if self.cur.len() - self.pos < want {
            self.reserve_cur(want);
        }
        !self.failed
    }

        if self.failed {
            return;
        }
        if self.wide.is_some() {
            if let Some(wide) = self.reserve_wide(1) {
                wide.push(u16::from(byte));
            }
        if !self.slow_room(1) {
            return;
        }
        if self.failed {
            return;
        }
        if self.failed {
            return;
        }
        if self.wide.is_some() {
            if let Some(wide) = self.reserve_wide(bytes.len()) {
                wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
            }
            if !self.slow_room(bytes.len()) {
                return;
            }
            let take = bytes
                .len()
                .min(CHUNK_BYTES - self.pos)
                .min(self.cur.len() - self.pos);
            if take == 0 {
                self.fail();
                return;
            }
        if self.failed {
            return;
        }
        let Some(total) = self
            .flushed
            .checked_add(self.pos)
            .and_then(|n| n.checked_add(units.len()))
        else {
            self.fail();
            return;
        };
        if total > self.limit {
            self.fail();
            return;
        }
        let mut wide: Vec<u16> = Vec::new();
        if wide.try_reserve(total).is_err() {
            self.fail();
            return;
        }
        self.flushed = 0;
    pub(crate) fn finish(mut self, strings: &mut StringArena) -> (StringId, Vec<u8>) {
    finish_ascii_escaped(out, bytes);
    write_escaped::<JsonBuf, true>(out, bytes);

    #[test]
    fn wide_mode_enforces_string_limit_and_stops_writes() {
        let mut buf = JsonBuf::default().with_limit(1024);
        buf.push_utf16(&[0x3042]);
        assert!(buf.is_wide());
        let chunk = vec![0x3042u16; 512];
        for _ in 0..3 {
            buf.push_utf16(&chunk);
        }
        assert!(buf.is_failed());
        let error = buf.check_js().expect_err("wide limit");
        assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
        assert_eq!(error.message, "Invalid string length");
        buf.push_byte_slow(b'x');
        buf.push_bytes_slow(b"more");
        assert!(buf.is_failed());
        assert!(buf.into_reusable_buf().is_none());

        let mut wide_bytes = JsonBuf::default().with_limit(1024);
        wide_bytes.push_utf16(&[0x3042]);
        let ascii_chunk = vec![b'a'; 512];
        for _ in 0..3 {
            wide_bytes.push_bytes_slow(&ascii_chunk);
        }
        assert!(wide_bytes.is_failed());
        assert!(wide_bytes.check_js().is_err());

        let mut latin_to_wide = JsonBuf::default().with_limit(1024);
        latin_to_wide.push_ascii(&vec![b'a'; 1024]);
        assert!(!latin_to_wide.is_failed());
        latin_to_wide.push_utf16(&[0x3042]);
        assert!(latin_to_wide.is_failed());
        assert!(latin_to_wide.check_js().is_err());
    }

    #[test]
    fn json_stringify_reports_catchable_range_error_at_arena_limit() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.heap.strings.set_max_string_units(16);
        let caught = engine
            .eval_script(
                r#"(function(){try{JSON.stringify({a:'xxxxxxxxxxxxxxxxxxxx'});return 'no error'}catch(e){return (e instanceof RangeError)+'|'+e.message}})()"#,
            )
            .expect("eval");
        assert_eq!(caught, "true|Invalid string length");
        let ok = engine
            .eval_script(r#"JSON.stringify({a:'xxxxxxxx'})"#)
            .expect("within limit");
        assert_eq!(ok, r#"{"a":"xxxxxxxx"}"#);
    }

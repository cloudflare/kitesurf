use crate::bigint::BigInt;
        for registration in &self.registrations {
            if registration.target.is_empty() {
                continue;
            }
            edges.value(registration.held);
            edges.weak(registration.target);
            edges.weak(registration.unregister_token);
        }
        for registration in &self.ready {
            Self::Frames(frames, message) => {
                if let Some(text) = message {
                    edges.value(Value::from_string(*text));
                }
                frames.iter().for_each(|frame| edges.code_name(frame.chunk));
            }
    /// True when `header` is an ordinary object with no elements, overflow/dict, or stack trace.
    #[inline(always)]
    pub(crate) fn is_plain_inline(header: &ObjHeader) -> bool {
            && header.elements.is_none()
            && header.aux == 0
            && header.shape != crate::value::ShapeId::DICT
            && header.flags & (FLAG_TRACE | FLAG_EXOTIC) == 0
    }

    #[inline]
    ) -> bool {
        if Self::is_plain_inline(header) {
            return false;
        }
    }

    #[inline(never)]
            cell_table_ptr: _,

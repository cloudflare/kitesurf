        let escaped_key = self.cur.kind == TokenKind::IdentEsc
        if escaped_key
            && self
                .escaped_key_text(self.cur.span)
                .is_none_or(|text| text == "__proto__")
        {
            return None;
        }
        let name = self.token_identifier_bytes(atom, sp, has_escape);
        Some(name == b"eval" || name == b"arguments")

            _ => {
                let mut lc = super::ChunkCursor::new(self, left, 0, alen);
                let mut rc = super::ChunkCursor::new(self, right, 0, blen);
                lc.eq_units(&mut rc)
            }

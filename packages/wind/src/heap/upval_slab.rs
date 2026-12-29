            assert!(
                (c << CHUNK_SHIFT) <= super::budget::MAX_UPVAL_LIST_INDEX - CHUNK_MASK,
                "UpvalListId chunk index exhausted 29-bit handle space"
            );
        let slot = self.large.len();
        assert!(
            slot <= super::budget::MAX_UPVAL_LIST_INDEX,
            "UpvalListId large index exhausted 29-bit handle space"
        );
        UpvalListId::pack(KIND_LARGE, slot as u32)

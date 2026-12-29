        let start = super::budget::checked_next_page_start(start);
        (0..PAGE_WORDS).all(|at| self.marks.word(base + at) == 0)
            let marks = self.marks.word(mark_base + at);
            crate::cold_sort::cold_sort_pages_desc(&mut self.pages.empty);

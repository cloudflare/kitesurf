    cell_table_ptr: &mut usize,
    cell_table_ptr: &mut usize,
    make_room_in_cells(
        cells,
        cell_table_ptr,
        last_room_request,
        Some((ptr, old_bytes, new_bytes)),
    );
    cell_table_ptr: &mut usize,
                    cell_table_ptr,
                    cell_table_ptr,
                    cell_table_ptr,
                ensure_growth_room_parts(cells, cell_table_ptr, strings, last_room, 0, 0, bytes);
    fn publish_cell_table(&mut self, ptr: usize) {
    }

                self.publish_cell_table(hint);
                self.publish_cell_table(current);
        make_room_in_cells(
            &mut self.cells,
            &mut self.cell_table_ptr,
            &mut self.last_room_request,
            req,
        );
            &mut self.cell_table_ptr,
            cell_table_ptr,
                grow_kind(
                    kind,
                    len,
                    value,
                    cells,
                    cell_table_ptr,
                    strings,
                    last_room_request,
                )
        self.ensure_string_view_room(id, wide);
        self.strings.with_view_slow(id, wide, read)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_string_view_room(&mut self, id: StringId, wide: bool) {

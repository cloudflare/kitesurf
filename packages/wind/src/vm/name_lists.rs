    pub(crate) fn clear_missing_atoms(&mut self) {
        if let Some(tables) = self.tables.as_deref_mut() {
            tables.missing_atoms.fill(MissingAtomEntry::EMPTY);
        }
    }

    pub(crate) fn json_layouts_mut(&mut self) -> &mut [JsonLayoutEntry; JSON_LAYOUTS] {
        &mut self.json_mut().layouts
        let layouts = self.name_lists.json_layouts_mut();

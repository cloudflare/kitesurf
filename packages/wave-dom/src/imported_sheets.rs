// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Imported stylesheets stand before the sheet that imports them, with the `@import`
//! conditions kept on the entry rather than written around its CSS text.

use std::sync::Arc;

use crate::sand_sheets::{SheetSpec, SheetTree};
use crate::sheets::sheet_has_page_wide_rules;
use crate::{
    AuthorSheetEntry, Document, DocumentStyleSheet, NodeId, SheetConditions, ShadowSheetEntry, Url,
};

impl Document {
    /// The key of the sheet that `node` owns, skipping sheets that an `@import` brought.
    pub fn sheet_key_of_owner(&self, node: NodeId) -> Option<u32> {
        if let Some(entry) = self
            .author_stylesheets
            .iter()
            .find(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
        {
            return Some(entry.key);
        }
        for (shadow, list) in &self.shadow_sheet_entries {
            let Some(data) = self
                .shadow_payload_idx(*shadow)
                .and_then(|i| self.shadows.get(i))
            else {
                continue;
            };
            for (pos, text) in list.iter().enumerate() {
                if text.import_parent.is_none()
                    && data
                        .sheet_owners
                        .get(pos)
                        .is_some_and(|(owner, _)| *owner == Some(node))
                {
                    return Some(text.key);
                }
            }
        }
        None
    }

    /// Insert the sheet of an `@import` immediately before its importing sheet, in import order.
    pub fn insert_imported_sheet(
        &mut self,
        parent_key: u32,
        css: Arc<str>,
        base_url: Option<&Url>,
        conditions: SheetConditions,
        import_order: u32,
    ) -> Option<u32> {
        if let Some(parent_idx) = self
            .author_stylesheets
            .iter()
            .position(|entry| entry.key == parent_key)
        {
            return self.insert_imported_document(
                parent_idx,
                parent_key,
                css,
                base_url,
                conditions,
                import_order,
            );
        }
        self.insert_imported_shadow(parent_key, css, base_url, conditions, import_order)
    }

    fn insert_imported_document(
        &mut self,
        parent_idx: usize,
        parent_key: u32,
        css: Arc<str>,
        base_url: Option<&Url>,
        conditions: SheetConditions,
        import_order: u32,
    ) -> Option<u32> {
        let parent = &self.author_stylesheets[parent_idx];
        let (owner, disabled, parent_sheet) = (parent.owner, parent.disabled, parent.sheet.clone());
        let mut insert_at = parent_idx;
        while insert_at > 0 {
            let prev = insert_at - 1;
            let order = sibling_order(&self.author_stylesheets, prev, parent_key);
            if order.is_some_and(|order| order > import_order) {
                insert_at -= 1;
            } else {
                break;
            }
        }
        let media_text = combined_media(&conditions.media);
        let (sheet, references) =
            self.build_stylesheet(css.as_ref(), media_text.as_deref(), base_url);
        sheet.set_disabled(disabled);
        self.note_attr_references(references);
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let page_wide = sheet_has_page_wide_rules(&sheet);
        let key = self.alloc_sheet_key();
        {
            let guard = self.shared_lock.read();
            self.stylist.insert_stylesheet_before(
                DocumentStyleSheet(sheet.clone()),
                DocumentStyleSheet(parent_sheet),
                &guard,
            );
        }
        let spec = SheetSpec {
            css: css.clone(),
            owner,
            tree: SheetTree::Document,
            media: None,
            media_conditions: &conditions.media,
            layer: conditions.layer.as_deref(),
            supports: conditions.supports.as_deref(),
            import_parent: Some(parent_key),
            disabled,
            base: base_url,
        };
        self.sand_insert_sheet(insert_at, spec);
        self.author_stylesheets.insert(
            insert_at,
            AuthorSheetEntry {
                key,
                sheet,
                css,
                base_url: base_url.cloned(),
                owner,
                media: None,
                conditions,
                import_parent: Some(parent_key),
                import_order,
                disabled,
                has_has_selector: features.has_relative,
                has_sibling_selector: features.has_sibling,
                rule_texts: None,
                load: 0,
            },
        );
        self.note_sand_sheets_changed();
        self.recompute_selector_features();
        self.restyle_for_sheet(false, page_wide);
        Some(key)
    }

    fn insert_imported_shadow(
        &mut self,
        parent_key: u32,
        css: Arc<str>,
        base_url: Option<&Url>,
        conditions: SheetConditions,
        import_order: u32,
    ) -> Option<u32> {
        let (shadow, parent_pos) =
            self.shadow_sheet_entries
                .iter()
                .find_map(|(shadow, list)| {
                    let pos = list.iter().position(|entry| entry.key == parent_key)?;
                    Some((*shadow, pos))
                })?;
        let payload = self.shadow_payload_idx(shadow)?;
        let (owner, parent_sheet) = {
            let data = self.shadows.get(payload)?;
            let (owner, sheet) = data.sheet_owners.get(parent_pos)?;
            (*owner, sheet.clone())
        };
        let list = self.shadow_sheet_entries.get(&shadow)?;
        let mut insert_at = parent_pos;
        while insert_at > 0 {
            let prev = insert_at - 1;
            let order = shadow_sibling_order(list, prev, parent_key);
            if order.is_some_and(|order| order > import_order) {
                insert_at -= 1;
            } else {
                break;
            }
        }
        let disabled = parent_sheet.0.disabled();
        let media_text = combined_media(&conditions.media);
        let (sheet, references) =
            self.build_stylesheet(css.as_ref(), media_text.as_deref(), base_url);
        sheet.set_disabled(disabled);
        self.note_attr_references(references);
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let page_wide = sheet_has_page_wide_rules(&sheet);
        let key = self.alloc_sheet_key();
        {
            let guard = self.shared_lock.read();
            let data = self.shadows.get_mut(payload)?;
            data.author_stylesheets.insert_stylesheet_before(
                DocumentStyleSheet(sheet.clone()),
                parent_sheet,
                &guard,
            );
            data.sheet_owners
                .insert(insert_at, (owner, DocumentStyleSheet(sheet)));
            data.author_styles_dirty = true;
        }
        let host = self.shadows.get(payload)?.host;
        let spec = SheetSpec {
            css: css.clone(),
            owner: owner.or(Some(shadow)),
            tree: SheetTree::Shadow(host),
            media: None,
            media_conditions: &conditions.media,
            layer: conditions.layer.as_deref(),
            supports: conditions.supports.as_deref(),
            import_parent: Some(parent_key),
            disabled,
            base: base_url,
        };
        self.sand_insert_sheet(insert_at, spec);
        self.shadow_sheet_entries.get_mut(&shadow)?.insert(
            insert_at,
            ShadowSheetEntry {
                key,
                css,
                media: None,
                conditions,
                import_parent: Some(parent_key),
                import_order,
            },
        );
        self.note_sand_sheets_changed();
        self.note_shadow_features(shadow, owner, features);
        self.note_rules(page_wide);
        Some(key)
    }
}

fn sibling_order(entries: &[AuthorSheetEntry], mut idx: usize, parent: u32) -> Option<u32> {
    loop {
        let entry = entries.get(idx)?;
        if entry.import_parent == Some(parent) {
            return Some(entry.import_order);
        }
        let parent_key = entry.import_parent?;
        idx = entries.iter().position(|entry| entry.key == parent_key)?;
    }
}

fn shadow_sibling_order(entries: &[ShadowSheetEntry], mut idx: usize, parent: u32) -> Option<u32> {
    loop {
        let entry = entries.get(idx)?;
        if entry.import_parent == Some(parent) {
            return Some(entry.import_order);
        }
        let parent_key = entry.import_parent?;
        idx = entries.iter().position(|entry| entry.key == parent_key)?;
    }
}

/// The conjunction of every media condition of an import chain, for Stylo's media list.
fn combined_media(conditions: &[String]) -> Option<String> {
    let mut queries: Vec<String> = vec![String::new()];
    for condition in conditions {
        let parts: Vec<&str> = condition
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            continue;
        }
        let mut next = Vec::new();
        for base in &queries {
            for part in &parts {
                if base.is_empty() {
                    next.push((*part).to_string());
                } else {
                    next.push(format!("{base} and {part}"));
                }
            }
        }
        queries = next;
    }
    let joined = queries.join(", ");
    (!joined.trim().is_empty()).then_some(joined)
}

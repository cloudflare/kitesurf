//! Form-control state, form validity and the select/option selection engine.
use crate::element::EL_CONTENTEDITABLE;
use crate::flat_tree;
use crate::{
    CaretHint, Damage, Document, EL_IS_LINK, ElementData, ElementState, FormControlState,
    FragmentKey, FxHashMap, FxHashSet, LocalName, NamespaceId, NodeId, NodeKind, ReplacedData, Url,
    is_form_control_element, is_text_field, keep_edits, tag_has_state_work,
};
use markup5ever::local_name;

#[cfg(test)]
use crate::FORM_VALIDITY_VISITED_ANCESTORS;

impl Document {
    /// Borrow the live form-control state for `node`.
    pub fn form_control_state(&self, node: NodeId) -> Option<&FormControlState> {
        match self.element(node)?.replaced()? {
            ReplacedData::FormControl(state) => Some(state),
            _ => None,
        }
    }

    /// Mutably borrow the live form-control state for `node`.
    pub fn form_control_state_mut(&mut self, node: NodeId) -> Option<&mut FormControlState> {
        let el = self.element_mut(node)?;
        match el.ensure_rare().replaced.as_deref_mut()? {
            ReplacedData::FormControl(state) => Some(state),
            _ => None,
        }
    }

    /// Borrow or allocate the live form-control state for `node`.
    pub fn ensure_form_control_state(&mut self, node: NodeId) -> Option<&mut FormControlState> {
        let has_form_state = self
            .element(node)
            .and_then(|el| el.replaced())
            .is_some_and(|data| matches!(data, ReplacedData::FormControl(_)));
        if !has_form_state {
            let default = self.default_form_control_state(node)?;
            let el = self.element_mut(node)?;
            let rare = el.ensure_rare();
            if rare.replaced.is_some() {
                return None;
            }
            rare.replaced = Some(Box::new(ReplacedData::FormControl(default)));
        }
        let el = self.element_mut(node)?;
        match el.ensure_rare().replaced.as_deref_mut()? {
            ReplacedData::FormControl(state) => Some(state),
            _ => None,
        }
    }

    /// Mutably borrow the replaced-element payload slot for `node`.
    pub fn replaced_mut(&mut self, node: NodeId) -> Option<&mut Option<Box<ReplacedData>>> {
        let el = self.element_mut(node)?;
        Some(&mut el.ensure_rare().replaced)
    }

    /// Synthesize the default form-control state from DOM attributes.
    pub fn default_form_control_state(&self, node: NodeId) -> Option<FormControlState> {
        let el = self.element(node)?;
        if !el.ns().is_html() {
            return None;
        }
        let name: &str = self.tag_name(el);
        let input_type = if name == "input" {
            self.attr(node, &local_name!("type"))
        } else {
            None
        };
        if name == "input" && input_type_matches(input_type, "checkbox") {
            return Some(FormControlState::Checkbox {
                checked: self.attr(node, &local_name!("checked")).is_some(),
                indeterminate: false,
            });
        }
        if name == "input" && input_type_matches(input_type, "radio") {
            return Some(FormControlState::Radio {
                checked: self.attr(node, &local_name!("checked")).is_some(),
            });
        }
        if name == "input" && input_type_matches(input_type, "range") {
            let (min, max, step) = self.range_constraints(node);
            let value = self
                .attr(node, &local_name!("value"))
                .and_then(|v| v.trim().parse::<f64>().ok())
                .unwrap_or((min + max) / 2.0);
            return Some(FormControlState::Range {
                value,
                min,
                max,
                step,
            });
        }
        if name == "input"
            && matches!(
                input_type.map(str::trim),
                Some("submit" | "button" | "reset" | "image")
            )
        {
            let label = self
                .attr(node, &local_name!("value"))
                .unwrap_or("")
                .to_owned();
            return Some(FormControlState::Button { label });
        }
        if name == "input" {
            let value = self
                .attr(node, &local_name!("value"))
                .unwrap_or("")
                .to_owned();
            let placeholder = self
                .attr(node, &local_name!("placeholder"))
                .unwrap_or("")
                .to_owned();
            let size = self
                .attr(node, &local_name!("size"))
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(20);
            let is_password = input_type_matches(input_type, "password");
            return Some(FormControlState::TextInput {
                value,
                placeholder,
                size,
                is_password,
                selection: (0, 0),
                value_dirty: false,
            });
        }
        if name == "textarea" {
            let value = flat_tree::text_content(self, node);
            let placeholder = self
                .attr(node, &local_name!("placeholder"))
                .unwrap_or("")
                .to_owned();
            let rows = self
                .attr(node, &local_name!("rows"))
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(2);
            let cols = self
                .attr(node, &local_name!("cols"))
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(20);
            return Some(FormControlState::TextArea {
                value,
                placeholder,
                rows,
                cols,
                selection: (0, 0),
                value_dirty: false,
            });
        }
        if name == "select" {
            let options = self.collect_select_options(node);
            let selected = self.select_selected_option(node);
            let selected_index =
                selected.and_then(|id| options.iter().position(|&(option, _, _, _)| option == id));
            let label = selected
                .map(|id| flat_tree::text_content(self, id))
                .unwrap_or_default();
            return Some(FormControlState::Select {
                selected_index,
                label,
            });
        }
        if name == "button" {
            let label = self
                .attr(node, &local_name!("value"))
                .map(str::to_owned)
                .unwrap_or_else(|| flat_tree::text_content(self, node));
            return Some(FormControlState::Button { label });
        }
        None
    }

    /// Give a live control what its attributes say now. Only the value stays once the user or a
    /// script has set one, and a script can still turn a password into plain text.
    pub(super) fn follow_attributes(&mut self, node: NodeId) {
        self.rare_doc_mut().changed_fields.insert(node);
        self.note_field_size(node);
        if self.form_control_state(node).is_none() {
            return;
        }
        let Some(mut fresh) = self.default_form_control_state(node) else {
            return;
        };
        let Some(live) = self.form_control_state_mut(node) else {
            return;
        };
        if is_text_field(live) || is_text_field(&fresh) {
            keep_edits(live, &mut fresh);
            *live = fresh;
        }
    }

    /// A `<textarea>` has other content, which is its value until the user or a script sets one.
    /// It never has boxes for its content.
    fn follow_content(&mut self, field: NodeId) {
        let is_edited = matches!(
            self.form_control_state(field),
            Some(FormControlState::TextArea {
                value_dirty: true,
                ..
            })
        );
        if !is_edited {
            self.follow_attributes(field);
            self.note_field_change(field);
        }
    }

    /// Take an edit of a text if it is the content of a text field. For other texts this returns
    /// false, and those have boxes of their own.
    pub(super) fn note_field_text(
        &mut self,
        parent: Option<NodeId>,
        text: NodeId,
        flips: bool,
    ) -> bool {
        let Some(field) = parent.filter(|&parent| self.is_text_of_field(parent, text)) else {
            return false;
        };
        if flips {
            self.mark_style_change_at(field);
            self.damage.insert(Damage::STYLE);
        }
        self.follow_content(field);
        true
    }

    pub(super) fn is_text_of_field(&self, parent: NodeId, child: NodeId) -> bool {
        self.text(child).is_some() && self.is_html_tag(parent, &local_name!("textarea"))
    }

    /// A field shows other text in the box that it has. The next layout does that text and nothing
    /// else, and selectors only see a change such as that of `:placeholder-shown`.
    pub(super) fn note_field_change(&mut self, node: NodeId) {
        self.rare_doc_mut().changed_fields.insert(node);
        self.note_field_size(node);
        let old = self.element(node).map(|el| el.state());
        // With `dir=auto` the direction comes from the value.
        // Every edit can change that.
        if self.state_now(node) == old && !self.is_auto_dir_scope(node) {
            return;
        }
        let precise = self.snapshot_before_change(node, None);
        self.refresh_element_state(node);
        self.mark_node_dirty(node, true, false);
        if !precise {
            self.mark_style_change_at(node);
        }
        self.damage.insert(Damage::STYLE);
    }

    /// With `field-sizing: content` another text gives the field another size.
    fn note_field_size(&mut self, node: NodeId) {
        use style::values::computed::FieldSizing;
        let is_content = |cv: &style::properties::ComputedValues| {
            cv.get_ui().field_sizing == FieldSizing::Content
        };
        if self.with_computed_style(node, is_content) == Some(true) {
            self.mark_layout_dirty(node);
            self.mark_damage(Damage::LAYOUT);
        }
    }

    /// The controls that show something else since this was last asked. No dirty mark tells about
    /// them, because all of their boxes can stay.
    pub fn take_changed_fields(&mut self) -> Vec<NodeId> {
        let rare = self.rare_doc.as_deref_mut();
        rare.map_or_else(Vec::new, |rare| rare.changed_fields.drain().collect())
    }

    fn refresh_form_control_state(&mut self, node: NodeId) {
        let precise = self.snapshot_before_change(node, None);
        self.refresh_element_state(node);
        self.mark_node_dirty(node, true, true);
        if !precise {
            self.mark_style_change_at(node);
        }
        self.mark_preserve_damage();
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
    }

    /// Set the live checkedness of a checkbox or radio input.
    pub fn set_checkbox_checked(&mut self, node: NodeId, checked: bool) -> bool {
        if !self.is_html_tag(node, &local_name!("input")) {
            return false;
        }
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        let (is_toggle, changed) = match state {
            FormControlState::Checkbox { checked: live, .. } => (true, *live != checked),
            FormControlState::Radio { checked: live } => (true, *live != checked),
            _ => (false, false),
        };
        if !is_toggle {
            self.refresh_form_control_state(node);
            return true;
        }
        if !changed {
            return true;
        }
        let precise = self.snapshot_before_change(node, None);
        if let Some(
            FormControlState::Checkbox { checked: live, .. }
            | FormControlState::Radio { checked: live },
        ) = self.ensure_form_control_state(node)
        {
            *live = checked;
        }
        self.refresh_element_state(node);
        // The layout bit feeds the style-only resolve's paint-node fallback.
        self.mark_node_dirty(node, true, true);
        if !precise {
            self.mark_style_change_at(node);
        }
        self.mark_damage(Damage::STYLE | Damage::PAINT);
        true
    }

    fn range_constraints(&self, node: NodeId) -> (f64, f64, f64) {
        let number = |attr: &LocalName, fallback| {
            self.attr(node, attr)
                .and_then(|raw| raw.trim().parse::<f64>().ok())
                .filter(|n| n.is_finite())
                .unwrap_or(fallback)
        };
        (
            number(&local_name!("min"), 0.0),
            number(&local_name!("max"), 100.0),
            number(&local_name!("step"), 1.0),
        )
    }

    /// Set the live value of a range input.
    pub fn set_range_input_value(&mut self, node: NodeId, value: f64) -> bool {
        if !value.is_finite() || !self.is_html_tag(node, &local_name!("input")) {
            return false;
        }
        let input_type = self.attr(node, &local_name!("type"));
        if !input_type_matches(input_type, "range") {
            return false;
        }
        // The shim resanitizes the value when min, max or step changes.
        // Painting needs the same scale, not the one cached at creation.
        let (min, max, step) = self.range_constraints(node);
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        *state = FormControlState::Range {
            value,
            min,
            max,
            step,
        };
        self.mark_preserve_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Set the live value of a text-like input or textarea.
    pub fn set_text_input_value(&mut self, node: NodeId, value: &str) -> bool {
        let is_textarea = self.is_html_tag(node, &local_name!("textarea"));
        let is_input = self.is_html_tag(node, &local_name!("input"))
            && is_text_like_input_type(self.attr(node, &local_name!("type")));
        if !is_textarea && !is_input {
            return false;
        }
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.caret_hint = None;
        }
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        match state {
            FormControlState::TextInput {
                value: live,
                selection,
                value_dirty,
                ..
            }
            | FormControlState::TextArea {
                value: live,
                selection,
                value_dirty,
                ..
            } => {
                if *live != value {
                    *live = value.to_owned();
                    let len = live.len();
                    *selection = (len, len);
                }
                *value_dirty = true;
            }
            _ => return false,
        }
        self.note_field_change(node);
        true
    }

    /// Set the selection of a text input or textarea. The caret is at `caret`, which is before
    /// `anchor` if the text was selected backwards.
    pub fn set_text_input_selection(&mut self, node: NodeId, anchor: usize, caret: usize) -> bool {
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        match state {
            FormControlState::TextInput {
                value, selection, ..
            }
            | FormControlState::TextArea {
                value, selection, ..
            } => {
                let max = value.len();
                let mut snapped = [anchor, caret];
                for at in &mut snapped {
                    *at = (*at).min(max);
                    while !value.is_char_boundary(*at) {
                        *at -= 1;
                    }
                }
                *selection = (snapped[0], snapped[1]);
            }
            _ => return false,
        }
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            let kept = rare.caret_hint.take();
            rare.caret_hint = kept.filter(|&(field, at, _)| (field, at) == (node, caret));
        }
        self.rare_doc_mut().changed_fields.insert(node);
        true
    }

    /// Keep what a click or a key knows about the caret that it is about to put at `caret`. The
    /// selection is set later, by a call that only has the offset.
    pub fn keep_caret_hint(&mut self, node: NodeId, caret: usize, hint: CaretHint) {
        self.rare_doc_mut().caret_hint = Some((node, caret, hint));
    }

    /// What is known about the caret of a text field besides its offset. A caret that a script has
    /// moved has no hint.
    pub fn caret_hint(&self, node: NodeId) -> CaretHint {
        let caret = match self.form_control_state(node) {
            Some(
                FormControlState::TextInput { selection, .. }
                | FormControlState::TextArea { selection, .. },
            ) => selection.1,
            _ => return CaretHint::default(),
        };
        let kept = self.rare_doc.as_deref().and_then(|rare| rare.caret_hint);
        let kept = kept.filter(|&(field, at, _)| (field, at) == (node, caret));
        kept.map(|(.., hint)| hint).unwrap_or_default()
    }

    /// Set the closed-select label of a select element.
    pub fn set_select_label(&mut self, node: NodeId, label: Option<&str>) -> bool {
        if !self.is_html_tag(node, &local_name!("select")) {
            return false;
        }
        let Some(state) = self.ensure_form_control_state(node) else {
            return false;
        };
        match state {
            FormControlState::Select { label: live, .. } => {
                *live = label.unwrap_or("").to_owned();
            }
            _ => return false,
        }
        self.mark_preserve_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::LAYOUT | Damage::PAINT);
        true
    }
    pub(super) fn has_state_from_children(&self) -> bool {
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| rare.has_state_from_children)
    }

    pub(super) fn mark_control_dirty_for_parent(&mut self, parent: NodeId) {
        if !self.has_state_from_children() {
            return;
        }
        let owner = if self.is_html_tag(parent, &local_name!("select"))
            || self.is_html_tag(parent, &local_name!("textarea"))
        {
            Some(parent)
        } else if self.is_html_tag(parent, &local_name!("optgroup")) {
            self.links(parent)
                .and_then(|links| links.parent)
                .filter(|id| self.is_html_tag(*id, &local_name!("select")))
        } else {
            None
        };
        if let Some(owner) = owner {
            self.rare_doc_mut().dirty_controls.insert(owner);
        }
    }

    pub(crate) fn finish_control_parse(&mut self, node: NodeId) {
        let is_control = self.is_html_tag(node, &local_name!("select"))
            || self.is_html_tag(node, &local_name!("textarea"));
        if !is_control {
            return;
        }
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.dirty_controls.remove(&node);
        }
        self.refresh_control_owner(node);
    }

    pub(crate) fn flush_dirty_controls(&mut self) {
        let dirty: Vec<NodeId> = match self.rare_doc.as_mut() {
            Some(rare) => rare.dirty_controls.drain().collect(),
            None => Vec::new(),
        };
        for id in dirty {
            if self.links(id).is_some() {
                self.refresh_control_owner(id);
            }
        }
        self.refresh_form_validity();
    }

    fn form_validity_referenced(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.invalid_controls.is_empty() || !rare.form_invalid.is_empty())
    }

    pub(super) fn set_control_invalid(&mut self, node: NodeId, invalid: bool) -> bool {
        if invalid {
            self.rare_doc_mut().invalid_controls.insert(node)
        } else {
            self.rare_doc
                .as_mut()
                .is_some_and(|rare| rare.invalid_controls.remove(&node))
        }
    }

    /// Records whether a page pattern rejects the input, then refreshes its `:invalid` state.
    pub fn set_control_pattern_invalid(&mut self, node: NodeId, invalid: bool) {
        if self.element(node).is_none() {
            return;
        }
        self.set_element_state(node, ElementState::INVALID, invalid);
        self.refresh_element_state(node);
    }

    pub(super) fn note_form_validity_attr(
        &mut self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) {
        if ns != NamespaceId::None || !matches!(&**local, "form" | "id") {
            return;
        }
        if self.is_html_element(node) && self.form_validity_referenced() {
            self.rare_doc_mut().form_validity_dirty = true;
        }
    }

    pub(super) fn note_form_validity_insert(
        &mut self,
        parent: NodeId,
        old_parent: Option<NodeId>,
        child: NodeId,
    ) {
        if self.form_validity_referenced() && self.element(child).is_some() {
            self.rare_doc_mut().form_validity_dirty = true;
        }
        if !self.has_state_from_children() {
            return;
        }
        let datalist = self.is_html_tag(parent, &local_name!("datalist"))
            || self.is_html_tag(child, &local_name!("datalist"))
            || old_parent.is_some_and(|old| self.is_html_tag(old, &local_name!("datalist")));
        if datalist {
            self.rare_doc_mut().has_datalist = true;
            self.refresh_descendant_states(child, false);
        }
    }

    pub(super) fn note_form_validity_remove(&mut self, child: NodeId) {
        if self.element(child).is_some() && self.form_validity_referenced() {
            self.rare_doc_mut().form_validity_dirty = true;
        }
    }

    fn form_by_id_in_tree(&self, id: &str, root: NodeId) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        let mut best: Option<NodeId> = None;
        self.for_each_fragment_node(FragmentKey::Id, id, |node| {
            if self.is_html_tag(node, &local_name!("form"))
                && self.is_in_document(node)
                && self.containing_shadow_root_id(node).unwrap_or(self.root) == root
                && best.is_none_or(|current| self.node_precedes(node, current))
            {
                best = Some(node);
            }
        });
        best
    }

    pub fn refresh_form_validity(&mut self) {
        let Some(rare) = self.rare_doc.as_deref() else {
            return;
        };
        if !rare.form_validity_dirty {
            return;
        }
        let controls: Vec<NodeId> = rare.invalid_controls.iter().copied().collect();
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.form_validity_dirty = false;
        }
        let mut seen: FxHashMap<NodeId, Option<NodeId>> = FxHashMap::default();
        let mut invalid: FxHashSet<NodeId> = FxHashSet::default();
        for control in controls {
            let mut passed: Vec<NodeId> = Vec::new();
            let mut inherited: Option<NodeId> = None;
            let mut current = self.links(control).and_then(|links| links.parent);
            while let Some(id) = current {
                let Some(links) = self.links(id) else {
                    break;
                };
                if links.kind == NodeKind::ShadowRoot {
                    break;
                }
                #[cfg(test)]
                FORM_VALIDITY_VISITED_ANCESTORS.with(|count| count.set(count.get() + 1));
                if let Some(&form) = seen.get(&id) {
                    inherited = form;
                    break;
                }
                passed.push(id);
                if self.is_html_tag(id, &local_name!("fieldset")) {
                    invalid.insert(id);
                }
                current = links.parent;
            }
            let mut form = inherited;
            for &id in passed.iter().rev() {
                if self.is_html_tag(id, &local_name!("form")) {
                    form = Some(id);
                }
                seen.insert(id, form);
            }
            let owner = match self.attr(control, &local_name!("form")) {
                Some(id) if self.is_in_document(control) => {
                    let root = self.containing_shadow_root_id(control).unwrap_or(self.root);
                    self.form_by_id_in_tree(id, root)
                }
                Some(_) => None,
                None => form,
            };
            if let Some(owner) = owner {
                invalid.insert(owner);
            }
        }
        let old = self
            .rare_doc
            .as_deref_mut()
            .map(|rare| std::mem::take(&mut rare.form_invalid))
            .unwrap_or_default();
        let changed: Vec<NodeId> = old.symmetric_difference(&invalid).copied().collect();
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.form_invalid = invalid;
        }
        for node in changed {
            if self.element(node).is_some() {
                self.refresh_state_and_mark(node);
            }
        }
    }

    fn refresh_control_owner(&mut self, node: NodeId) {
        if self.is_html_tag(node, &local_name!("select")) {
            self.refresh_select_and_options(node);
        } else if self.is_html_tag(node, &local_name!("textarea")) {
            self.refresh_element_state(node);
        } else if self.is_html_tag(node, &local_name!("optgroup")) {
            if let Some(select) = select_ancestor(self, node) {
                self.refresh_select_and_options(select);
            } else {
                self.refresh_descendant_states(node, true);
            }
        }
    }

    pub(crate) fn collect_select_options(&self, select: NodeId) -> Vec<(NodeId, bool, bool, bool)> {
        let mut options = Vec::new();
        let mut stack = Vec::new();
        self.push_children_reversed(select, &mut stack);
        while let Some(id) = stack.pop() {
            let Some(el) = self.element(id) else {
                continue;
            };
            let is_html = el.ns().is_html();
            if is_html && &**self.tag_name(el) == "option" {
                let disabled = self.attr(id, &local_name!("disabled")).is_some()
                    || control_disabled_by_ancestor(self, id);
                let explicit = self.attr(id, &local_name!("selected")).is_some();
                let checked = el.state().contains(ElementState::CHECKED);
                options.push((id, disabled, explicit, checked));
                continue;
            }
            if is_html && &**self.tag_name(el) == "selectedcontent" {
                continue;
            }
            if is_html && &**self.tag_name(el) == "select" && id != select {
                continue;
            }
            self.push_children_reversed(id, &mut stack);
        }
        options
    }

    pub(super) fn refresh_select_and_options(&mut self, select: NodeId) {
        for id in self.reset_selection(select) {
            self.refresh_state_and_mark(id);
        }
    }

    /// Choose the selected option again and return all options. Only those that stop or start to
    /// be selected match other selectors by that.
    fn reset_selection(&mut self, select: NodeId) -> Vec<NodeId> {
        let options = self.collect_select_options(select);
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        let current_selected = self.select_selected_option(select);
        let current_exists = current_selected
            .is_some_and(|selected| options.iter().any(|&(id, _, _, _)| id == selected));
        let mut first_enabled = None;
        let mut checked_enabled = None;
        let mut last_explicit = None;
        let mut any_explicit = false;
        for &(id, disabled, explicit, checked) in &options {
            if explicit {
                any_explicit = true;
                last_explicit = Some(id);
            }
            if disabled {
                continue;
            }
            first_enabled.get_or_insert(id);
            if checked && checked_enabled.is_none() {
                checked_enabled = Some(id);
            }
        }
        let (selected, has_selection) = if multiple {
            (None, any_explicit)
        } else if current_exists {
            (current_selected, true)
        } else if last_explicit.is_some() {
            (last_explicit, true)
        } else if let Some(id) = checked_enabled {
            (Some(id), true)
        } else {
            (first_enabled, first_enabled.is_some())
        };
        self.set_select_selection(select, selected, has_selection);
        options.into_iter().map(|(id, ..)| id).collect()
    }

    fn select_selected_option(&self, select: NodeId) -> Option<NodeId> {
        self.element(select)
            .and_then(|el| el.rare())
            .and_then(|rare| rare.selected_option)
    }

    fn select_owner_ancestor(&self, node: NodeId) -> Option<NodeId> {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_html_tag(id, &local_name!("select")) {
                return Some(id);
            }
            current = self.next_ancestor_for_dirty(id);
        }
        None
    }

    fn has_selectedcontent_ancestor(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_html_tag(id, &local_name!("selectedcontent")) {
                return true;
            }
            if self.is_html_tag(id, &local_name!("select")) {
                return false;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    fn is_selectedcontent_insertion(&self, child: NodeId) -> bool {
        if self.is_html_tag(child, &local_name!("selectedcontent")) {
            return true;
        }
        self.links(child)
            .is_some_and(|links| links.first_child().is_some())
            && crate::parse::subtree_contains_selectedcontent(self, child)
    }

    pub(super) fn maybe_sync_inserted_selectedcontent(&mut self, parent: NodeId, child: NodeId) {
        if !self.has_selectedcontent_elements() || !self.is_selectedcontent_insertion(child) {
            return;
        }
        if self.has_selectedcontent_ancestor(parent) {
            return;
        }
        let Some(select) = self.select_owner_ancestor(parent) else {
            return;
        };
        self.refresh_select_and_options(select);
        let selected = self.select_selected_option(select);
        crate::parse::sync_selectedcontent(self, select, selected);
    }

    fn set_select_selection(
        &mut self,
        select: NodeId,
        selected: Option<NodeId>,
        has_selection: bool,
    ) {
        let old = self.select_selected_option(select);
        if let Some(el) = self.element_mut(select) {
            let rare = el.ensure_rare();
            rare.selected_option = selected;
            rare.select_has_selection = has_selection;
        }
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if old != selected || (multiple && self.has_selectedcontent_elements()) {
            if let Some(old) = old.filter(|&id| Some(id) != selected) {
                if self.element(old).is_some() {
                    self.refresh_state_and_mark(old);
                }
            }
            if let Some(new) = selected.filter(|&id| Some(id) != old) {
                if self.element(new).is_some() {
                    self.refresh_state_and_mark(new);
                }
            }
            crate::parse::sync_selectedcontent(self, select, selected);
        }
        self.refresh_state_and_mark(select);
    }

    pub(super) fn select_on_option_selected_added(&mut self, option: NodeId) {
        let Some(select) = select_ancestor(self, option) else {
            self.refresh_state_and_mark(option);
            return;
        };
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if multiple {
            if let Some(el) = self.element_mut(select) {
                el.ensure_rare().select_has_selection = true;
            }
            self.refresh_state_and_mark(option);
            self.refresh_state_and_mark(select);
            return;
        }
        self.set_select_selection(select, Some(option), true);
        self.refresh_state_and_mark(option);
        self.refresh_state_and_mark(select);
    }

    pub(super) fn select_on_option_selected_removed(&mut self, option: NodeId) {
        let Some(select) = select_ancestor(self, option) else {
            self.refresh_state_and_mark(option);
            return;
        };
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if multiple {
            self.refresh_select_and_options(select);
            self.refresh_state_and_mark(option);
            return;
        }
        let current = self.select_selected_option(select);
        if current == Some(option) {
            let fallback = self
                .collect_select_options(select)
                .into_iter()
                .find_map(|(id, disabled, _, _)| (!disabled).then_some(id));
            self.set_select_selection(select, fallback, fallback.is_some());
        }
        self.refresh_state_and_mark(option);
        self.refresh_state_and_mark(select);
    }

    fn update_select_for_inserted_option(&mut self, select: NodeId, option: NodeId) {
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        let explicit = self.attr(option, &local_name!("selected")).is_some();
        if multiple {
            if explicit {
                let already_selected = self
                    .element(select)
                    .is_some_and(|el| el.rare().is_some_and(|rare| rare.select_has_selection));
                if !already_selected {
                    if let Some(el) = self.element_mut(select) {
                        el.ensure_rare().select_has_selection = true;
                    }
                    self.refresh_state_and_mark(select);
                }
            }
            return;
        }
        let old = self.select_selected_option(select);
        let new_selected = if explicit {
            Some(option)
        } else if old.is_none() {
            let disabled = self.attr(option, &local_name!("disabled")).is_some()
                || control_disabled_by_ancestor(self, option);
            if disabled {
                old
            } else {
                Some(option)
            }
        } else {
            old
        };
        if new_selected != old {
            self.set_select_selection(select, new_selected, new_selected.is_some());
        }
    }

    fn subtree_contains_option(&self, root: NodeId) -> bool {
        if self.is_html_tag(root, &local_name!("option")) {
            return true;
        }
        if self.element(root).is_none() {
            return false;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let mut child = self.links(id).and_then(|links| links.first_child());
            while let Some(child_id) = child {
                child = self.links(child_id).and_then(|links| links.next_sibling);
                if self.is_html_tag(child_id, &local_name!("option")) {
                    return true;
                }
                if self.is_html_tag(child_id, &local_name!("selectedcontent"))
                    || self.is_html_tag(child_id, &local_name!("select"))
                {
                    continue;
                }
                if self.element(child_id).is_some() {
                    stack.push(child_id);
                }
            }
        }
        false
    }

    fn refresh_select_after_child_insert(&mut self, select: NodeId, child: NodeId) {
        if self.has_selectedcontent_elements() && self.is_selectedcontent_insertion(child) {
            self.refresh_select_and_options(select);
            let selected = self.select_selected_option(select);
            crate::parse::sync_selectedcontent(self, select, selected);
        }
        if self.is_html_tag(child, &local_name!("option")) {
            self.update_select_for_inserted_option(select, child);
        } else if self.subtree_contains_option(child) {
            self.refresh_select_and_options(select);
        } else {
            self.refresh_state_and_mark(select);
        }
    }

    fn refresh_select_after_child_remove(&mut self, select: NodeId, child: NodeId) {
        let multiple = self.attr(select, &local_name!("multiple")).is_some();
        if self.is_html_tag(child, &local_name!("option")) {
            let explicit = self.attr(child, &local_name!("selected")).is_some();
            let current = self.select_selected_option(select);
            if (multiple && explicit) || (!multiple && current == Some(child)) {
                self.reset_selection(select);
            }
            self.refresh_state_and_mark(child);
            self.refresh_state_and_mark(select);
        } else if self.subtree_contains_option(child) {
            self.refresh_select_and_options(select);
        } else {
            self.refresh_state_and_mark(select);
        }
    }

    pub(super) fn update_control_after_child_insert(&mut self, parent: NodeId, child: NodeId) {
        if self.is_html_tag(parent, &local_name!("select")) {
            self.refresh_select_after_child_insert(parent, child);
        } else if self.is_html_tag(parent, &local_name!("optgroup")) {
            if let Some(select) = select_ancestor(self, parent) {
                self.refresh_select_after_child_insert(select, child);
            } else {
                self.refresh_descendant_states(child, true);
                self.maybe_sync_inserted_selectedcontent(parent, child);
            }
        } else if self.is_html_tag(parent, &local_name!("textarea")) {
            self.follow_content(parent);
        } else {
            self.maybe_sync_inserted_selectedcontent(parent, child);
        }
    }

    pub(super) fn update_control_after_child_remove(&mut self, parent: NodeId, child: NodeId) {
        if self.is_html_tag(parent, &local_name!("select")) {
            self.refresh_select_after_child_remove(parent, child);
        } else if self.is_html_tag(parent, &local_name!("optgroup")) {
            if let Some(select) = select_ancestor(self, parent) {
                self.refresh_select_after_child_remove(select, child);
            }
        } else if self.is_html_tag(parent, &local_name!("textarea")) {
            self.follow_content(parent);
        }
    }
}

fn element_value_is_empty(doc: &Document, node: NodeId, name: &str) -> bool {
    match doc.form_control_state(node) {
        Some(FormControlState::TextInput {
            value,
            value_dirty: true,
            ..
        })
        | Some(FormControlState::TextArea {
            value,
            value_dirty: true,
            ..
        }) => return value.is_empty(),
        _ => {}
    }
    if name == "textarea" {
        let mut child = doc.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            let is_text = doc
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::Text);
            if is_text && doc.text_len(id) > 0 {
                return false;
            }
            child = doc.links(id).and_then(|links| links.next_sibling);
        }
        return true;
    }
    doc.attr(node, &local_name!("value"))
        .is_none_or(str::is_empty)
}
pub(super) fn is_contenteditable(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.flags & EL_CONTENTEDITABLE != 0)
}
pub(super) fn input_type_matches(raw: Option<&str>, expected: &str) -> bool {
    raw.is_some_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

fn is_text_like_input_type(raw: Option<&str>) -> bool {
    let Some(value) = raw else {
        return true;
    };
    let value = value.trim();
    const EXCLUDED: &[&str] = &[
        "checkbox", "radio", "range", "hidden", "file", "button", "submit", "reset", "image",
        "color",
    ];
    !EXCLUDED
        .iter()
        .any(|excluded| value.eq_ignore_ascii_case(excluded))
}

pub(crate) fn select_ancestor(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        let el = doc.element(id)?;
        if !el.ns().is_html() {
            return None;
        }
        let name: &str = doc.tag_name(el);
        if name == "select" {
            return Some(id);
        }
        if name == "optgroup" {
            current = doc.links(id).and_then(|links| links.parent);
            continue;
        }
        return None;
    }
    None
}

fn option_is_selected(doc: &Document, option: NodeId) -> bool {
    let Some(select) = select_ancestor(doc, option) else {
        return doc.attr(option, &local_name!("selected")).is_some();
    };
    if doc.attr(select, &local_name!("multiple")).is_some() {
        return doc.attr(option, &local_name!("selected")).is_some();
    }
    doc.element(select)
        .and_then(|el| el.rare())
        .is_some_and(|rare| rare.selected_option == Some(option))
}

pub(crate) fn control_disabled_by_ancestor(doc: &Document, node: NodeId) -> bool {
    let is_option = doc
        .element(node)
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "option");
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(id) = current {
        if let Some(el) = doc.element(id) {
            if el.ns().is_html() {
                let name: &str = doc.tag_name(el);
                if is_option
                    && name == "optgroup"
                    && doc.attr(id, &local_name!("disabled")).is_some()
                {
                    return true;
                }
                if name == "fieldset" && doc.attr(id, &local_name!("disabled")).is_some() {
                    return true;
                }
            }
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    false
}
pub(super) fn static_element_state(doc: &Document, node: NodeId, el: &ElementData) -> ElementState {
    if !tag_has_state_work(&doc.attr_pool, el) {
        let mut state = ElementState::DEFINED | ElementState::READONLY;
        if el.flags & EL_CONTENTEDITABLE != 0 {
            state.remove(ElementState::READONLY);
            state.insert(ElementState::READWRITE);
        }
        if el.flags & EL_IS_LINK != 0 {
            state.insert(ElementState::UNVISITED);
        }
        return state;
    }
    let mut state = ElementState::empty();
    let name: &str = doc.tag_name(el);
    let html = el.ns().is_html();
    if !html || !name.contains('-') {
        state.insert(ElementState::DEFINED);
    }
    let is_control = is_form_control_element(&doc.attr_pool, el);
    if is_control {
        let disabled_ancestor = doc
            .rare_doc
            .as_ref()
            .is_some_and(|rare| rare.disabled_container_attr_count > 0)
            && control_disabled_by_ancestor(doc, node);
        let disabled = doc.attr(node, &local_name!("disabled")).is_some() || disabled_ancestor;
        if disabled {
            state.insert(ElementState::DISABLED);
        } else {
            state.insert(ElementState::ENABLED);
        }
    }
    if html && matches!(name, "input" | "select" | "textarea") {
        if doc.attr(node, &local_name!("required")).is_some() {
            state.insert(ElementState::REQUIRED);
        } else {
            state.insert(ElementState::OPTIONAL_);
        }
    }
    let input_type = if html && name == "input" {
        doc.attr(node, &local_name!("type"))
    } else {
        None
    };
    let is_checkbox = html && name == "input" && input_type_matches(input_type, "checkbox");
    let is_radio = html && name == "input" && input_type_matches(input_type, "radio");
    let checked_attr = html && name == "input" && doc.attr(node, &local_name!("checked")).is_some();
    let live_state = doc.form_control_state(node);
    let live_checked = match live_state {
        Some(FormControlState::Checkbox { checked, .. }) => Some(*checked),
        Some(FormControlState::Radio { checked }) => Some(*checked),
        _ => None,
    };
    let checked = live_checked.unwrap_or(checked_attr);
    if checked {
        state.insert(ElementState::CHECKED);
    }
    if matches!(
        live_state,
        Some(FormControlState::Checkbox {
            indeterminate: true,
            ..
        })
    ) {
        state.insert(ElementState::INDETERMINATE);
    }
    if html && name == "option" {
        let selected = option_is_selected(doc, node);
        if selected {
            state.insert(ElementState::CHECKED);
        }
    }
    let disabled = state.contains(ElementState::DISABLED);
    let readonly_attr = html
        && matches!(name, "input" | "textarea")
        && doc.attr(node, &local_name!("readonly")).is_some();
    let barred = html
        && matches!(name, "input" | "select" | "textarea" | "button")
        && (disabled
            || (matches!(name, "input" | "textarea") && readonly_attr)
            || control_in_datalist(doc, node)
            || (name == "input"
                && ["hidden", "reset", "button", "image"]
                    .iter()
                    .any(|kind| input_type_matches(input_type, kind)))
            || (name == "button"
                && doc.attr(node, &local_name!("type")).is_some_and(|raw| {
                    let raw = raw.trim();
                    raw.eq_ignore_ascii_case("reset") || raw.eq_ignore_ascii_case("button")
                })));
    let text_like = html && name == "input" && is_text_like_input_type(input_type);
    let editable = ((text_like || (html && name == "textarea")) && !disabled && !readonly_attr)
        || is_contenteditable(doc, node);
    if editable {
        state.insert(ElementState::READWRITE);
    } else {
        state.insert(ElementState::READONLY);
    }
    let mut value_empty = false;
    if html && matches!(name, "input" | "textarea") {
        let placeholder = doc.attr(node, &local_name!("placeholder")).unwrap_or("");
        value_empty = element_value_is_empty(doc, node, name);
        if !placeholder.is_empty() && value_empty {
            state.insert(ElementState::PLACEHOLDER_SHOWN);
        }
    }
    if html && matches!(name, "form" | "fieldset") {
        let invalid = doc
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.form_invalid.contains(&node));
        state.insert(if invalid {
            ElementState::INVALID
        } else {
            ElementState::VALID
        });
    } else if html && matches!(name, "input" | "textarea") && !barred {
        let required = state.contains(ElementState::REQUIRED);
        let is_submit = name == "input" && input_type_matches(input_type, "submit");
        let missing = required
            && !is_submit
            && if is_checkbox || is_radio {
                !checked
            } else {
                value_empty
            };
        let pattern_invalid = doc.rare_doc.as_deref().is_some_and(|rare| {
            rare.dynamic_state
                .get(&node)
                .is_some_and(|state| state.contains(ElementState::INVALID))
        });
        let valid = !missing
            && !pattern_invalid
            && (name != "input" || is_submit || input_value_is_valid(doc, node, input_type));
        state.insert(if valid {
            ElementState::VALID
        } else {
            ElementState::INVALID
        });
    } else if html && name == "select" && !barred {
        let required = state.contains(ElementState::REQUIRED);
        let valid = !required || !select_value_missing(doc, node);
        state.insert(if valid {
            ElementState::VALID
        } else {
            ElementState::INVALID
        });
    } else if html && name == "button" && !barred {
        state.insert(ElementState::VALID);
    }
    if html
        && matches!(name, "details" | "dialog")
        && doc.attr(node, &local_name!("open")).is_some()
    {
        state.insert(ElementState::OPEN);
    }
    if el.flags & EL_IS_LINK != 0 {
        state.insert(ElementState::UNVISITED);
    }
    state
}

fn select_value_missing(doc: &Document, select: NodeId) -> bool {
    let has_selection = doc
        .element(select)
        .and_then(|el| el.rare())
        .is_some_and(|rare| rare.select_has_selection);
    if !has_selection {
        return true;
    }
    // A list that takes several options has no single selected one.
    let Some(selected) = doc.select_selected_option(select) else {
        return false;
    };
    let empty = match doc.attr(selected, &local_name!("value")) {
        Some(value) => value.is_empty(),
        None => flat_tree::text_content(doc, selected).trim().is_empty(),
    };
    if !empty
        || doc.links(selected).and_then(|links| links.parent) != Some(select)
        || doc.attr(select, &local_name!("multiple")).is_some()
        || doc
            .attr(select, &local_name!("size"))
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .is_some_and(|size| size > 1)
    {
        return false;
    }
    doc.collect_select_options(select)
        .first()
        .is_some_and(|&(first, ..)| first == selected)
}

fn control_in_datalist(doc: &Document, node: NodeId) -> bool {
    if !doc
        .rare_doc
        .as_deref()
        .is_some_and(|rare| rare.has_datalist)
    {
        return false;
    }
    let mut current = doc.links(node).and_then(|links| links.parent);
    for _ in 0..256 {
        let Some(id) = current else {
            return false;
        };
        if doc.is_html_tag(id, &local_name!("datalist")) {
            return true;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    false
}

fn input_value_text<'a>(doc: &'a Document, node: NodeId) -> &'a str {
    match doc.form_control_state(node) {
        Some(FormControlState::TextInput {
            value,
            value_dirty: true,
            ..
        }) => value.as_str(),
        _ => doc.attr(node, &local_name!("value")).unwrap_or(""),
    }
}

fn parse_number_text(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

fn strip_ascii_whitespace(value: &str) -> String {
    value
        .replace('\r', "")
        .replace('\n', "")
        .trim_matches(|ch| matches!(ch, '\t' | '\n' | '\x0C' | '\r' | ' '))
        .to_owned()
}

fn is_valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.rsplit_once('@') else {
        return false;
    };
    let local_ok = !local.is_empty()
        && local
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "!#$%&'*+/=?^_`{|}~-.".contains(ch));
    let domain_ok = !domain.is_empty()
        && domain.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=63).contains(&bytes.len())
                && bytes[0].is_ascii_alphanumeric()
                && bytes[bytes.len() - 1].is_ascii_alphanumeric()
                && bytes
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        });
    local_ok && domain_ok
}

fn input_numeric_valid(doc: &Document, node: NodeId) -> bool {
    let live = match doc.form_control_state(node) {
        Some(FormControlState::Range { value, .. }) => Some(*value),
        _ => None,
    };
    let Some(value) = live.or_else(|| parse_number_text(input_value_text(doc, node))) else {
        return true;
    };
    let attr = |name: &LocalName| doc.attr(node, name).and_then(parse_number_text);
    !attr(&local_name!("min")).is_some_and(|min| value < min)
        && !attr(&local_name!("max")).is_some_and(|max| value > max)
}

fn input_value_is_valid(doc: &Document, node: NodeId, input_type: Option<&str>) -> bool {
    let Some(kind) = input_type.map(str::trim) else {
        return true;
    };
    if kind.eq_ignore_ascii_case("number") || kind.eq_ignore_ascii_case("range") {
        return input_numeric_valid(doc, node);
    }
    let is_email = kind.eq_ignore_ascii_case("email");
    if !is_email && !kind.eq_ignore_ascii_case("url") {
        return true;
    }
    let value = strip_ascii_whitespace(input_value_text(doc, node));
    if value.is_empty() {
        return true;
    }
    if !is_email {
        return Url::parse(&value).is_ok();
    }
    if doc.attr(node, &local_name!("multiple")).is_none() {
        return is_valid_email(&value);
    }
    value
        .split(',')
        .all(|part| is_valid_email(&strip_ascii_whitespace(part)))
}

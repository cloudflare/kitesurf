// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Form-control HTML element prototype installation.

use wind::host::HostHooks;
use wind::vm::Vm;
use crate::state::{install_ctor, make_proto};
use crate::wind_interface;

use super::form_elements::*;
use super::forms::*;
use super::helpers::*;
use super::html_element::html_rel_list_get;
use super::html_elements::*;
use super::install::DomProtos;
use super::select::*;

wind_interface! {
    fn install_validation_members(vm, host, proto) {
        readonly "willValidate" => control_will_validate_get;
        readonly "validity" => control_validity_get;
        readonly "validationMessage" => control_validation_message_get;
        method "setCustomValidity" => input_set_custom_validity;
        method "checkValidity" => input_check_validity;
        method "reportValidity" => input_check_validity;
    }
}

wind_interface! {
    fn install_input_proto(vm, host, proto) {
        ctor "HTMLInputElement" => ctor_illegal;
        prop "value" => (input_value_get, input_value_set);
        prop "files" => (input_files_get, input_files_set);
        prop "defaultValue" => (input_default_value_get, input_default_value_set);
        prop "checked" => (input_checked_get, input_checked_set);
        prop "defaultChecked" => (input_default_checked_get, input_default_checked_set);
        prop "type" => (input_type_get, input_type_set);
        prop "name" => (input_name_get, input_name_set);
        prop "disabled" => (input_disabled_get, input_disabled_set);
        prop "required" => (input_required_get, input_required_set);
        prop "readOnly" => (input_read_only_get, input_read_only_set);
        prop "placeholder" => (input_placeholder_get, input_placeholder_set);
        prop "autocomplete" => (input_autocomplete_get, input_autocomplete_set);
        prop "min" => (input_min_get, input_min_set);
        prop "max" => (input_max_get, input_max_set);
        prop "step" => (input_step_get, input_step_set);
        prop "pattern" => (input_pattern_get, input_pattern_set);
        prop "accept" => (input_accept_get, input_accept_set);
        prop "formAction" => (input_form_action_get, input_form_action_set);
        prop "size" => (input_size_get, input_size_set);
        prop "formEnctype" => (input_form_enctype_get, input_form_enctype_set);
        prop "formMethod" => (input_form_method_get, input_form_method_set);
        prop "formNoValidate" => (
            input_form_no_validate_get,
            input_form_no_validate_set
        );
        prop "formTarget" => (input_form_target_get, input_form_target_set);
        prop "src" => (input_src_get, input_src_set);
        prop "alt" => (input_alt_get, input_alt_set);
        prop "dirName" => (input_dir_name_get, input_dir_name_set);
        prop "align" => (input_align_get, input_align_set);
        prop "useMap" => (input_use_map_get, input_use_map_set);
        prop "width" => (input_width_get, input_width_set);
        prop "height" => (input_height_get, input_height_set);
        readonly "willValidate" => control_will_validate_get;
        readonly "validity" => control_validity_get;
        readonly "validationMessage" => control_validation_message_get;
        method "reportValidity" => input_check_validity;
        prop "multiple" => (input_multiple_get, input_multiple_set);
        reflect {
            bool "switch" => "switch";
        }
        prop "selectionStart" => (selection_start_get, selection_start_set);
        prop "selectionEnd" => (selection_end_get, selection_end_set);
        readonly "form" => input_form_get;
        readonly "labels" => input_labels_get;
        method "setSelectionRange" => input_set_selection_range;
        method "select" => input_select;
        method "checkValidity" => input_check_validity;
        method "setCustomValidity" => input_set_custom_validity;
    }
}

wind_interface! {
    fn install_textarea_proto(vm, host, proto) {
        ctor "HTMLTextAreaElement" => ctor_illegal;
        prop "value" => (textarea_value_get, textarea_value_set);
        prop "defaultValue" => (textarea_default_value_get, textarea_default_value_set);
        prop "name" => (textarea_name_get, textarea_name_set);
        prop "disabled" => (textarea_disabled_get, textarea_disabled_set);
        prop "required" => (textarea_required_get, textarea_required_set);
        prop "readOnly" => (textarea_read_only_get, textarea_read_only_set);
        prop "placeholder" => (textarea_placeholder_get, textarea_placeholder_set);
        prop "rows" => (textarea_rows_get, textarea_rows_set);
        prop "cols" => (textarea_cols_get, textarea_cols_set);
        reflect {
            string "autocomplete" => "autocomplete";
            string "dirName" => "dirname";
            string "wrap" => "wrap";
        }
        prop "selectionStart" => (selection_start_get, selection_start_set);
        prop "selectionEnd" => (selection_end_get, selection_end_set);
        readonly "form" => input_form_get;
        method "setSelectionRange" => input_set_selection_range;
        method "select" => input_select;
        method "checkValidity" => input_check_validity;
        method "setCustomValidity" => input_set_custom_validity;
        readonly "willValidate" => control_will_validate_get;
        readonly "validity" => control_validity_get;
        readonly "validationMessage" => control_validation_message_get;
        method "reportValidity" => input_check_validity;
    }
}

wind_interface! {
    fn install_select_proto(vm, host, proto) {
        ctor "HTMLSelectElement" => ctor_illegal;
        prop "value" => (select_value_get, select_value_set);
        prop "name" => (select_name_get, select_name_set);
        prop "size" => (select_size_get, select_size_set);
        reflect {
            bool "disabled" => "disabled";
            bool "required" => "required";
            bool "multiple" => "multiple";
            string "autocomplete" => "autocomplete";
        }
        readonly "options" => select_options_get;
        prop "selectedIndex" => (select_selected_index_get, select_selected_index_set);
        readonly "selectedOptions" => select_selected_options_get;
        readonly "type" => select_type_get;
        readonly "form" => select_form_get;
        readonly "willValidate" => control_will_validate_get;
        readonly "validity" => control_validity_get;
        readonly "validationMessage" => control_validation_message_get;
        method "checkValidity" => select_check_validity;
        method "reportValidity" => select_check_validity;
        method "setCustomValidity" => input_set_custom_validity;
        method "add" => select_add;
    }
}

wind_interface! {
    fn install_option_proto(vm, host, proto) {
        ctor "HTMLOptionElement" => option_ctor;
        prop "value" => (option_value_get, option_value_set);
        prop "text" => (option_text_get, option_text_set);
        prop "label" => (option_label_get, option_label_set);
        reflect {
            bool "disabled" => "disabled";
        }
        prop "selected" => (option_selected_get, option_selected_set);
        reflect {
            bool "defaultSelected" => "selected";
        }
        readonly "index" => option_index_get;
        readonly "form" => option_form_get;
    }
}

wind_interface! {
    fn install_button_proto(vm, host, proto) {
        ctor "HTMLButtonElement" => ctor_illegal;
        prop "type" => (button_type_get, button_type_set);
        reflect {
            string "value" => "value";
        }
        prop "name" => (button_name_get, button_name_set);
        reflect {
            bool "disabled" => "disabled";
            bool "formNoValidate" => "formnovalidate";
            string "formTarget" => "formtarget";
        }
        readonly "form" => button_form_get;
        prop "formAction" => (button_form_action_get, button_form_action_set);
        prop "formMethod" => (button_form_method_get, button_form_method_set);
        prop "formEnctype" => (button_form_enctype_get, button_form_enctype_set);
        readonly "willValidate" => control_will_validate_get;
        readonly "validity" => control_validity_get;
        readonly "validationMessage" => control_validation_message_get;
        method "checkValidity" => button_check_validity;
        method "reportValidity" => button_check_validity;
        method "setCustomValidity" => input_set_custom_validity;
    }
}

wind_interface! {
    fn install_form_proto(vm, host, proto) {
        ctor "HTMLFormElement" => ctor_illegal;
        prop "action" => (form_action_get, form_action_set);
        prop "method" => (form_method_get, form_method_set);
        prop "enctype" => (form_enctype_get, form_enctype_set);
        prop "encoding" => (form_enctype_get, form_enctype_set);
        prop "autocomplete" => (form_autocomplete_get, form_autocomplete_set);
        prop "name" => (form_name_get, form_name_set);
        reflect {
            string "target" => "target";
            string "rel" => "rel";
            bool "noValidate" => "novalidate";
        }
        readonly "relList" => html_rel_list_get;
        readonly "elements" => form_elements_get;
        method "submit" => form_submit;
        method "requestSubmit" => form_request_submit;
        method "reset" => form_reset;
        method "checkValidity" => form_check_validity;
        method "reportValidity" => form_check_validity;
    }
}

pub(super) fn install_forms_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, protos: &DomProtos) {
    let validity_proto = make_proto(vm, None);
    install_ctor(vm, host, "ValidityState", validity_proto, ctor_illegal);
    declare_hidden_proto(vm, "__ks_validity_state_proto", validity_proto);
    install_to_string_tag(vm, host, validity_proto, "ValidityState");

    // HTMLElement-level constraint validation covers HTMLFieldSetElement.
    install_validation_members(vm, host, protos.html_element);
    install_input_proto(vm, host, protos.html_input);
    install_textarea_proto(vm, host, protos.html_textarea);
    install_select_proto(vm, host, protos.html_select);
    install_option_proto(vm, host, protos.html_option);
    install_ctor_shared(vm, host, "Option", protos.html_option, option_ctor);
    install_button_proto(vm, host, protos.html_button);
    for proto in [protos.html_output, protos.html_object] {
        install_validation_members(vm, host, proto);
    }
    install_form_proto(vm, host, protos.html_form);
}

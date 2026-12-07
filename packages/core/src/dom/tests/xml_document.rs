// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::dom::xml_document::{decode, is_well_formed, leading_doctype, Doctype, XmlDocument};

fn well_formed(text: &str) -> bool {
    is_well_formed(text, leading_doctype(text).as_ref())
}

fn decoded(bytes: &[u8], charset: Option<&str>) -> Option<(&'static str, String)> {
    decode(bytes, charset).map(|(encoding, text)| (encoding.name(), text.into_owned()))
}

#[test]
fn documents_without_a_root_element_are_not_well_formed() {
    for text in [
        "",
        "  \n ",
        "<?xml version='1.0'?><!-- none -->",
        "hello",
        "<!DOCTYPE r>",
    ] {
        assert!(!well_formed(text), "{text:?}");
    }
}

#[test]
fn malformed_markup_is_not_well_formed() {
    for text in [
        "<r><a></b></r>",
        "<r><a>",
        "<r/><s/>",
        "<r/>junk",
        "<r a='1' a='2'/>",
        "<r a=1/>",
        "<p:r/>",
        "<r>&nbsp;</r>",
        "<r>a & b</r>",
        "<r>a < b</r>",
        "\u{a0}<r/>",
        "<\u{d7}/>",
        "<!doctype r><r/>",
    ] {
        assert!(!well_formed(text), "{text:?}");
    }
}

#[test]
fn doctypes_with_quoted_brackets_and_internal_subsets_are_well_formed() {
    for text in [
        "<r><a x='1'/>t</r>",
        "\u{feff}<r/>",
        r#"<!DOCTYPE r SYSTEM "a>b.dtd"><r/>"#,
        r#"<!DOCTYPE r [<!ENTITY e "]">]><r>&e;</r>"#,
        "<!DOCTYPE r [<!-- ] -->]><r/>",
        "<?xml version='1.0'?>\n<?pi x?><!-- c --><!DOCTYPE r><r/>",
        "<p:r xmlns:p='urn:p'/>",
    ] {
        assert!(well_formed(text), "{text:?}");
    }
}

#[test]
fn undeclared_entities_pass_only_with_an_external_subset_and_no_standalone() {
    let xhtml = concat!(
        r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "#,
        r#""http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">"#,
        "<html xmlns='http://www.w3.org/1999/xhtml'>&nbsp;</html>",
    );
    assert!(well_formed(xhtml));
    assert!(well_formed("<!DOCTYPE r SYSTEM ''><r>&x;</r>"));
    assert!(!well_formed("<!DOCTYPE r [<!ENTITY y 'y'>]><r>&x;</r>"));
    assert!(!well_formed(
        "<?xml version='1.0' standalone='yes'?><!DOCTYPE r SYSTEM 'r.dtd'><r>&x;</r>"
    ));
}

#[test]
fn leading_doctype_reads_the_name_and_ids() {
    let doctype = |name: &str, public_id: &str, system_id: &str, external: bool| Doctype {
        name: name.to_string(),
        public_id: public_id.to_string(),
        system_id: system_id.to_string(),
        external,
    };
    assert_eq!(
        leading_doctype(r#"<!DOCTYPE html PUBLIC "-//p" 'a>b.dtd'><html/>"#),
        Some(doctype("html", "-//p", "a>b.dtd", true))
    );
    assert_eq!(
        leading_doctype("<?xml version='1.0'?><!-- c -->\n<!DOCTYPE r SYSTEM \"\"><r/>"),
        Some(doctype("r", "", "", true))
    );
    assert_eq!(
        leading_doctype("<!DOCTYPE r[<!ENTITY e 'x'>]><r/>"),
        Some(doctype("r", "", "", false))
    );
    assert_eq!(leading_doctype("<r/>"), None);
    assert_eq!(leading_doctype("<r/><!DOCTYPE r>"), None);
}

#[test]
fn the_byte_order_mark_wins_then_the_charset_then_the_declaration() {
    let utf16le: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain("<x>\u{e9}</x>".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(
        decoded(&utf16le, Some("windows-1252")),
        Some(("UTF-16LE", "<x>\u{e9}</x>".into()))
    );
    let declared = b"<?xml version='1.0' encoding='windows-1252'?><x>\xe6\xa9\x9f</x>";
    assert_eq!(
        decoded(declared, None).map(|(_, text)| text),
        Some("<?xml version='1.0' encoding='windows-1252'?><x>\u{e6}\u{a9}\u{178}</x>".into())
    );
    assert_eq!(
        decoded(declared, Some("utf-8")).map(|(_, text)| text),
        Some("<?xml version='1.0' encoding='windows-1252'?><x>\u{6a5f}</x>".into())
    );
    assert_eq!(
        decoded(b"<x/>", Some("bogus")).map(|(name, _)| name),
        Some("UTF-8")
    );
    assert_eq!(
        decoded(b"<?xml version='1.0' encoding='utf-16'?><x/>", None).map(|(name, _)| name),
        Some("UTF-8")
    );
}

#[test]
fn bytes_that_do_not_decode_give_no_text() {
    assert_eq!(decoded(b"<x>\xff</x>", None), None);
    assert_eq!(
        decoded(b"<?xml version='1.0' encoding='no-such'?><x/>", None),
        None
    );
    assert_eq!(decoded(b"<x/>", Some("iso-2022-kr")), None);
}

#[test]
fn parse_builds_the_document_and_reports_its_encoding_and_doctype() {
    let bytes =
        b"<?xml version='1.0' encoding='windows-1252'?><!DOCTYPE r SYSTEM 's'><r id='a'>\xe9</r>";
    let parsed = XmlDocument::parse(bytes, None, "https://example.test/doc.xml").expect("document");
    assert_eq!(parsed.encoding(), "windows-1252");
    assert_eq!(parsed.doctype_name().as_deref(), Some("r"));
    assert_eq!(parsed.doctype_system_id(), "s");
    let dom = parsed.into_handle();
    let element = u32::try_from(dom.get_element_by_id("a")).expect("element");
    assert_eq!(dom.text_content(element), "\u{e9}");
    assert!(XmlDocument::parse(b"<r>", None, "https://example.test/").is_none());
}

use super::{
    ElementData, NamespaceId, EL_HAS_EXPORTPARTS, EL_HAS_ID, EL_HAS_PART, EL_HAS_PRES_HINTS,
    EL_HAS_STYLE_ATTR,
};
use crate::text_buf::StringInterner;
use markup5ever::{local_name, ns, LocalName, Namespace, Prefix};
use std::mem::size_of;
use style::values::AtomIdent;

fn make_element(pool: &mut super::AttrPool, name: &str, ns: NamespaceId) -> ElementData {
    let key = pool.names.key(&LocalName::from(name), ns);
    ElementData::new(key, None)
}

#[test]
fn element_data_fits_one_cache_line() {
    #[cfg(all(not(debug_assertions), target_pointer_width = "64"))]
    assert!(size_of::<ElementData>() <= 32);
    #[cfg(all(not(debug_assertions), target_pointer_width = "32"))]
    assert!(size_of::<ElementData>() <= 24);
    #[cfg(all(debug_assertions, target_pointer_width = "64"))]
    assert!(size_of::<ElementData>() <= 32);
}

#[test]
fn an_element_can_have_more_than_65535_attributes_and_classes() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    let mut element = make_element(&mut pool, "div", NamespaceId::Html);
    for i in 0..70_000 {
        let name = LocalName::from(format!("a{i}"));
        element.push_fresh_attr(&mut pool, &mut interner, name, NamespaceId::None, None, "v");
    }
    assert_eq!(element.attr_len(), 70_000);
    let last = LocalName::from("a69999");
    assert_eq!(element.attr(&pool, &interner, &last), Some("v"));

    let mut other = make_element(&mut pool, "div", NamespaceId::Html);
    let classes: String = (0..70_000).map(|i| format!("c{i} ")).collect();
    let (class, none) = (local_name!("class"), NamespaceId::None);
    other.set_attr(&mut pool, &mut interner, class, none, None, &classes);
    assert_eq!(other.class_len(), 70_000);
    let last_class = AtomIdent::from("c69999");
    assert_eq!(other.classes(&pool).last(), Some(&last_class));

    // This list no longer ends the pool, so the next attribute moves all of it.
    let next = LocalName::from("b");
    element.set_attr(&mut pool, &mut interner, next.clone(), none, None, "w");
    assert_eq!(element.attr(&pool, &interner, &next), Some("w"));
    assert_eq!(element.attr(&pool, &interner, &last), Some("v"));
}

#[test]
fn identical_class_texts_share_one_token_range() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    let (class, none) = (local_name!("class"), NamespaceId::None);
    let mut first = make_element(&mut pool, "div", NamespaceId::Html);
    let mut second = make_element(&mut pool, "div", NamespaceId::Html);
    first.set_attr(&mut pool, &mut interner, class.clone(), none, None, "a b c");
    second.set_attr(&mut pool, &mut interner, class.clone(), none, None, "a b c");
    assert_eq!(pool.classes.len(), 3);
    assert_eq!(first.class_start, second.class_start);
    assert_eq!(first.classes(&pool), second.classes(&pool));
    assert_eq!(second.classes(&pool).len(), 3);

    // Changing one element leaves the shared range that the other points at untouched.
    second.set_attr(&mut pool, &mut interner, class.clone(), none, None, "a b d");
    assert_eq!(first.classes(&pool)[2], AtomIdent::from("c"));
    assert_eq!(second.classes(&pool)[2], AtomIdent::from("d"));
    assert_eq!(pool.classes.len(), 6);

    // The parse path finds the same range, and clearing the pool drops it.
    let mut third = make_element(&mut pool, "div", NamespaceId::Html);
    third.push_fresh_attr(&mut pool, &mut interner, class.clone(), none, None, "a b c");
    assert_eq!(third.class_start, first.class_start);
    assert_eq!(pool.classes.len(), 6);
    pool.clear();
    let mut fourth = make_element(&mut pool, "div", NamespaceId::Html);
    fourth.set_attr(&mut pool, &mut interner, class, none, None, "a b c");
    assert_eq!(fourth.classes(&pool).len(), 3);
    assert_eq!(pool.classes.len(), 3);
}

#[test]
fn long_class_texts_are_not_shared() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    let text = "alpha beta gamma delta epsilon zeta";
    let mut first = make_element(&mut pool, "div", NamespaceId::Html);
    let mut second = make_element(&mut pool, "div", NamespaceId::Html);
    first.set_attr(
        &mut pool,
        &mut interner,
        local_name!("class"),
        NamespaceId::None,
        None,
        text,
    );
    second.set_attr(
        &mut pool,
        &mut interner,
        local_name!("class"),
        NamespaceId::None,
        None,
        text,
    );
    assert_eq!(pool.classes.len(), 12);
    assert_eq!(first.classes(&pool), second.classes(&pool));
}

#[test]
fn empty_id_clears_flag_and_does_not_match() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    let mut element = make_element(&mut pool, "div", NamespaceId::Html);
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("id"),
        NamespaceId::None,
        None,
        "",
    );
    assert_eq!(element.flags & EL_HAS_ID, 0);
    assert!(element.id_str(&pool, &interner).is_none());
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("id"),
        NamespaceId::None,
        None,
        "x",
    );
    assert_ne!(element.flags & EL_HAS_ID, 0);
    assert_eq!(element.id_str(&pool, &interner), Some("x"));
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("id"),
        NamespaceId::None,
        None,
        "",
    );
    assert_eq!(element.flags & EL_HAS_ID, 0);
    assert!(element.id_str(&pool, &interner).is_none());
}

#[test]
fn namespace_id_round_trips() {
    assert_eq!(size_of::<NamespaceId>(), 1);
    let cases = [
        (NamespaceId::Html, ns!(html)),
        (NamespaceId::Svg, ns!(svg)),
        (NamespaceId::MathMl, ns!(mathml)),
        (NamespaceId::XLink, ns!(xlink)),
        (NamespaceId::Xml, ns!(xml)),
        (NamespaceId::Xmlns, ns!(xmlns)),
        (NamespaceId::None, ns!()),
    ];
    for (id, namespace) in cases {
        assert_eq!(NamespaceId::from_markup5ever(&namespace), id);
        assert_eq!(id.to_markup5ever(), namespace);
    }
    assert!(NamespaceId::Html.is_html());
    assert!(!NamespaceId::Html.is_svg());
    assert!(NamespaceId::Svg.is_svg());
    assert!(!NamespaceId::Svg.is_html());
    let unknown = Namespace::from("https://example.test/custom");
    assert_eq!(NamespaceId::from_markup5ever(&unknown), NamespaceId::Custom);
    assert_eq!(NamespaceId::from_markup5ever(&ns!()), NamespaceId::None);
    assert!(NamespaceId::Custom.is_custom());
}

#[test]
fn string_interner_dedups_and_resolves() {
    let mut interner = StringInterner::new();
    assert!(interner.is_empty());
    let first = interner.intern("hello");
    let second = interner.intern("hello");
    assert_eq!(first, second);
    assert_eq!(interner.len(), 1);
    assert_eq!(interner.get(first), "hello");
    let other = interner.intern("world");
    assert_ne!(other, first);
    assert_eq!(interner.len(), 2);
    assert_eq!(interner.get(other), "world");
    let empty_a = interner.intern("");
    let empty_b = interner.intern("");
    assert_eq!(empty_a, empty_b);
    assert_eq!(interner.get(empty_a), "");
    let unicode = interner.intern("héllo 🌍");
    assert_eq!(interner.intern("héllo 🌍"), unicode);
    assert_eq!(interner.get(unicode), "héllo 🌍");
    assert_eq!(interner.len(), 4);
    interner.clear();
    assert!(interner.is_empty());
    assert_eq!(interner.len(), 0);
    let fresh = interner.intern("fresh");
    assert_eq!(interner.get(fresh), "fresh");
}

#[test]
fn attributes_set_get_remove_and_sync_id_and_classes() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    let mut element = make_element(&mut pool, "div", NamespaceId::Html);
    assert!(element.id_str(&pool, &interner).is_none());
    assert!(element.classes(&pool).is_empty());
    assert!(element.attrs(&pool).is_empty());

    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("id"),
        NamespaceId::None,
        None,
        "main",
    );
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("class"),
        NamespaceId::None,
        None,
        "alpha  beta\tgamma",
    );
    assert_eq!(element.id_str(&pool, &interner), Some("main"));
    assert_eq!(
        element.classes(&pool),
        &[
            AtomIdent::from("alpha"),
            AtomIdent::from("beta"),
            AtomIdent::from("gamma")
        ]
    );
    assert_eq!(element.attrs(&pool).len(), 2);
    assert_eq!(
        element.attr(&pool, &interner, &local_name!("id")),
        Some("main")
    );
    assert_eq!(
        element.attr(&pool, &interner, &local_name!("class")),
        Some("alpha  beta\tgamma")
    );
    assert_eq!(element.attr(&pool, &interner, &local_name!("title")), None);
    assert!(element.has_attr(&pool, &local_name!("id")));
    assert!(element.has_attr(&pool, &local_name!("class")));
    assert!(!element.has_attr(&pool, &local_name!("title")));

    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("id"),
        NamespaceId::None,
        None,
        "secondary",
    );
    assert_eq!(element.attrs(&pool).len(), 2);
    assert_eq!(element.id_str(&pool, &interner), Some("secondary"));
    assert_eq!(
        element.attr(&pool, &interner, &local_name!("id")),
        Some("secondary")
    );

    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("class"),
        NamespaceId::None,
        None,
        "only",
    );
    assert_eq!(element.classes(&pool), &[AtomIdent::from("only")]);

    let xlink = Prefix::from("xlink");
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("href"),
        NamespaceId::XLink,
        Some(xlink.clone()),
        "https://example.test/",
    );
    assert_eq!(element.attr(&pool, &interner, &local_name!("href")), None);
    assert_eq!(
        element.attr_ns(&pool, &interner, &local_name!("href"), NamespaceId::XLink),
        Some("https://example.test/")
    );
    assert!(!element.has_attr(&pool, &local_name!("href")));
    let idx = element
        .attrs(&pool)
        .iter()
        .position(|attr| attr.name.ns() == NamespaceId::XLink)
        .expect("xlink attr exists");
    let slot = element.attr_start + idx as u32;
    assert_eq!(pool.prefix(slot), Some(&xlink));
    assert_eq!(
        interner.get(element.attrs(&pool)[idx].value),
        "https://example.test/"
    );

    element.remove_attr(&mut pool, &local_name!("id"), NamespaceId::Html);
    assert_eq!(element.id_str(&pool, &interner), Some("secondary"));
    element.remove_attr(&mut pool, &local_name!("id"), NamespaceId::None);
    assert!(element.id_str(&pool, &interner).is_none());
    assert_eq!(element.attr(&pool, &interner, &local_name!("id")), None);
    assert!(!element.has_attr(&pool, &local_name!("id")));
    assert_eq!(element.classes(&pool), &[AtomIdent::from("only")]);

    element.remove_attr(&mut pool, &local_name!("class"), NamespaceId::None);
    assert!(element.classes(&pool).is_empty());
    assert!(!element.has_attr(&pool, &local_name!("class")));

    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("id"),
        NamespaceId::None,
        None,
        "keep",
    );
    element.remove_attr(&mut pool, &local_name!("title"), NamespaceId::None);
    assert_eq!(element.id_str(&pool, &interner), Some("keep"));
    assert_eq!(element.attrs(&pool).len(), 2);
}

#[test]
fn svg_xlink_href_and_html_href_keep_their_namespaces() {
    let doc = crate::Document::from_html(
        "<!doctype html><a id='html' href='https://example.test/html'></a>\
             <svg><use id='svg' xlink:href='#icon'></use></svg>",
    );
    let html_a = doc.get_element_by_id("html").expect("html anchor");
    let svg_use = doc.get_element_by_id("svg").expect("svg use");
    assert_eq!(
        doc.attr(html_a, &local_name!("href")),
        Some("https://example.test/html")
    );
    assert_eq!(doc.attr(svg_use, &local_name!("href")), None);
    let pool = doc.attr_pool();
    let element = doc.element(svg_use).expect("use element");
    let href = element
        .attrs(pool)
        .iter()
        .find(|attr| pool.names.name(attr.name) == &local_name!("href"))
        .expect("xlink href");
    assert_eq!(href.name.ns(), NamespaceId::XLink);
    assert_eq!(doc.strings().get(href.value), "#icon");
}

#[test]
fn attr_flags_track_set_and_remove_with_unindexed_id() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    let mut element = make_element(&mut pool, "div", NamespaceId::Html);
    assert_eq!(element.flags, 0);
    for (name, value) in [
        ("style", "color: red"),
        ("width", "10"),
        ("part", "a"),
        ("exportparts", "b:c"),
    ] {
        element.set_attr(
            &mut pool,
            &mut interner,
            LocalName::from(name),
            NamespaceId::None,
            None,
            value,
        );
    }
    assert_ne!(element.flags & EL_HAS_STYLE_ATTR, 0);
    assert_ne!(element.flags & EL_HAS_PRES_HINTS, 0);
    assert_ne!(element.flags & EL_HAS_PART, 0);
    assert_ne!(element.flags & EL_HAS_EXPORTPARTS, 0);

    let before = interner.len();
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("id"),
        NamespaceId::None,
        None,
        "hero",
    );
    assert_eq!(interner.len(), before + 1);
    assert_eq!(
        element.attr(&pool, &interner, &local_name!("id")),
        Some("hero")
    );
    assert_ne!(element.flags & EL_HAS_ID, 0);

    for name in ["style", "width", "part", "exportparts"] {
        element.remove_attr(&mut pool, &LocalName::from(name), NamespaceId::None);
    }
    assert_eq!(element.flags, EL_HAS_ID);
    element.remove_attr(&mut pool, &local_name!("id"), NamespaceId::None);
    assert_eq!(element.flags, 0);
}

#[test]
fn removing_one_presentational_hint_keeps_flag_for_remaining_hint() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    let mut element = make_element(&mut pool, "div", NamespaceId::Html);
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("width"),
        NamespaceId::None,
        None,
        "10",
    );
    element.set_attr(
        &mut pool,
        &mut interner,
        local_name!("height"),
        NamespaceId::None,
        None,
        "20",
    );
    assert_ne!(element.flags & EL_HAS_PRES_HINTS, 0);
    assert!(element.remove_attr(&mut pool, &local_name!("width"), NamespaceId::None));
    assert_ne!(element.flags & EL_HAS_PRES_HINTS, 0);
    assert!(element.remove_attr(&mut pool, &local_name!("height"), NamespaceId::None));
    assert_eq!(element.flags & EL_HAS_PRES_HINTS, 0);
}

#[test]
fn expanded_presentational_hint_attrs_set_flag() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    for name in [
        "display",
        "width",
        "height",
        "bgcolor",
        "align",
        "valign",
        "dir",
        "border",
        "nowrap",
        "color",
        "size",
        "face",
        "cellpadding",
        "cellspacing",
        "background",
        "bordercolor",
        "clear",
        "frame",
        "frameborder",
        "hspace",
        "leftmargin",
        "marginheight",
        "marginwidth",
        "noshade",
        "rules",
        "text",
        "topmargin",
        "type",
        "vspace",
        "wrap",
    ] {
        let mut element = make_element(&mut pool, "div", NamespaceId::Html);
        element.set_attr(
            &mut pool,
            &mut interner,
            LocalName::from(name),
            NamespaceId::None,
            None,
            "1",
        );
        assert_ne!(
            element.flags & EL_HAS_PRES_HINTS,
            0,
            "{name} should set pres hint flag"
        );
    }
    for (ns, name) in [(NamespaceId::Xml, "width"), (NamespaceId::None, "WIDTH")] {
        let mut element = make_element(&mut pool, "div", NamespaceId::Html);
        element.set_attr(
            &mut pool,
            &mut interner,
            LocalName::from(name),
            ns,
            None,
            "1",
        );
        assert_eq!(
            element.flags & EL_HAS_PRES_HINTS,
            0,
            "{name} must not set pres hint flag"
        );
    }
}

#[test]
fn link_flag_tracks_href_on_html_link_elements() {
    let mut pool = super::AttrPool::new();
    let mut interner = StringInterner::new();
    for tag in ["a", "area", "link"] {
        let mut element = make_element(&mut pool, tag, NamespaceId::Html);
        assert_eq!(element.flags & super::EL_IS_LINK, 0);
        element.set_attr(
            &mut pool,
            &mut interner,
            local_name!("href"),
            NamespaceId::None,
            None,
            "https://example.test/",
        );
        assert_ne!(element.flags & super::EL_IS_LINK, 0);
        element.remove_attr(&mut pool, &local_name!("href"), NamespaceId::None);
        assert_eq!(element.flags & super::EL_IS_LINK, 0);
    }
    let mut div = make_element(&mut pool, "div", NamespaceId::Html);
    div.set_attr(
        &mut pool,
        &mut interner,
        local_name!("href"),
        NamespaceId::None,
        None,
        "https://example.test/",
    );
    assert_eq!(div.flags & super::EL_IS_LINK, 0);
    let mut anchor = make_element(&mut pool, "a", NamespaceId::Html);
    anchor.push_fresh_attr(
        &mut pool,
        &mut interner,
        local_name!("title"),
        NamespaceId::None,
        None,
        "t",
    );
    assert_eq!(anchor.flags & super::EL_IS_LINK, 0);
    anchor.push_fresh_attr(
        &mut pool,
        &mut interner,
        local_name!("href"),
        NamespaceId::None,
        None,
        "#top",
    );
    assert_ne!(anchor.flags & super::EL_IS_LINK, 0);
}

// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm benchmark entrypoint retaining the full Sand engine in a cdylib.

#![deny(unsafe_code)]

use sand::cascade::{apply::ResolveEnv, resolve_document, rule_index::build_rule_index, DocumentStyles};
use sand::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, NodeId, TestDom};
use sand::ua_defaults::DEFAULT_HTML_UA_CSS;
use sand::SandConfig;

const BENCH_CSS: &str = r#"
@layer base { .card { --gap: 4px; --pad: var(--gap) calc(var(--gap) * 2); padding: var(--pad); box-shadow: 0 1px 2px rgba(0, 0, 0, 0.2); } }
@layer theme { .card { color: oklch(60% 0.1 240); transform: translateX(1px); } } @media (min-width: 10px) { .card.open { background: color-mix(in oklch, red, white 30%); } }
@container (min-width: 10px) { .row { display: flex; filter: blur(1px); } } .grid { display: grid; grid-template-columns: repeat(2, minmax(10px, 1fr)); gap: 2px; }
.grid > .item { clip-path: polygon(0 0, 100% 0, 50% 100%); } .btn:hover { transform: rotate(calc(1turn / 8)) scale(1.1); }
"#;

const ROLES: [(&str, &str); 6] = [
    ("div", "card"),
    ("div", "row"),
    ("h2", "title"),
    ("button", "btn"),
    ("div", "grid"),
    ("div", "item"),
];

fn build_dom(elem_count: u32) -> TestDom {
    let mut dom = TestDom::new();
    let root = dom.root();
    let (mut card, mut row, mut grid) = (root, root, root);
    for index in 0..elem_count {
        let role = index as usize % ROLES.len();
        let (tag, class) = ROLES[role];
        let parent = match role {
            0 => root,
            1 => card,
            2 | 3 => row,
            4 => card,
            _ => grid,
        };
        let node = dom.create_element(tag);
        dom.set_attr(node, "class", class);
        dom.append_child(parent, node);
        match role {
            0 => card = node,
            1 => row = node,
            4 => grid = node,
            _ => {}
        }
    }
    dom
}

fn checksum_styles(styles: &DocumentStyles, dom: &TestDom) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for index in 0..dom.node_count() {
        let id = styles.style_for(index);
        let boxed = styles.pool.get(id);
        let words = [
            id.0,
            boxed.font_size.to_bits(),
            boxed.display as u32,
            boxed.rare_layout.0,
            boxed.paint.0,
        ];
        for word in words {
            hash = (hash ^ word).wrapping_mul(0x0100_0193);
        }
    }
    hash
}

#[allow(unsafe_code)]
#[no_mangle]
pub extern "C" fn sand_wasm_bench(elem_count: u32, iters: u32) -> u32 {
    let mut dom = build_dom(elem_count);
    let media = DefaultMediaEnv::default();
    let config = SandConfig {
        ua_stylesheet: DEFAULT_HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let index = build_rule_index(&config.ua_stylesheet, &[BENCH_CSS], &media, &config.limits);
    let env = ResolveEnv {
        viewport_width: media.width,
        viewport_height: media.height,
        container_width: media.width,
        container_height: media.height,
        element_id: 0,
        sibling_index: 1,
        sibling_count: 1,
        dark_mode: false,
        root_font_size: 16.0,
        ch_ratio: 0.5,
        ex_ratio: 0.5,
        ic_ratio: 1.0,
        cap_ratio: 0.7,
        is_root: false,
    };
    let mut styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[BENCH_CSS]);
    if elem_count == 0 {
        styles.release_intern_tables();
        return 0;
    }
    let mut checksum = 0u32;
    for iter in 0..iters {
        let node = NodeId((iter + 1) % elem_count + 1);
        let class = if (iter & 1) == 0 { "card open" } else { "card" };
        dom.set_attr(node, "class", class);
        let count =
            styles.restyle_for_class_change(&dom, &index, node, "open", env, &config.limits);
        checksum = checksum.wrapping_add(count as u32);
    }
    checksum = checksum.wrapping_add(checksum_styles(&styles, &dom));
    styles.release_intern_tables();
    checksum
}

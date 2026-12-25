// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `%RegExpStringIteratorPrototype%` and iterator instance state.

use super::*;

const PROTO_KEY: &str = "\0ks_regexp_iter_proto";
const STATE_KEY: &str = "\0ks_regexp_iter_state";

fn parent_iterator_proto(vm: &mut Vm) -> Option<Oid> {
    let iterator_atom = vm.atoms.intern("Iterator");
    let iterator = vm.global_binding(iterator_atom)?.value.as_object()?;
    let proto_atom = crate::atom::Atom::PROTOTYPE;
    let mut host = crate::DefaultHost;
    get_property(vm, &mut host, V::from_object(iterator), proto_atom)
        .ok()?
        .as_object()
}

pub(super) fn install_iterator_proto(vm: &mut Vm, ctor: Oid) -> R<()> {
    let parent = parent_iterator_proto(vm).or(vm.intrinsics.object_proto);
    let proto_id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        parent,
    );
    vm.root_temp(V::from_object(proto_id));
    ensure_dict(vm, proto_id);
    add_native(
        vm,
        proto_id,
        "next",
        super::regexp_match_all_next,
        0,
        METHOD,
    );
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, "RegExp String Iterator");
    vm.root_temp(tag);
    dict_put_atom(vm, proto_id, tag_atom, PFlags::CONFIGURABLE, tag);
    legacy::hidden_put(vm, ctor, PROTO_KEY, V::from_object(proto_id));
    Ok(())
}

pub(super) fn create_iterator(vm: &mut Vm, ctor: Oid, state: V) -> R<V> {
    let proto = legacy::hidden_get(vm, ctor, PROTO_KEY)
        .and_then(V::as_object)
        .ok_or_else(|| type_err("missing RegExp String Iterator prototype"))?;
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class2,
        ShapeId::EMPTY,
        Some(proto),
    );
    ensure_dict(vm, id);
    legacy::hidden_put(vm, id, STATE_KEY, state);
    Ok(V::from_object(id))
}

pub(super) fn iterator_state(vm: &mut Vm, this: V) -> R<V> {
    let id = this
        .as_object()
        .ok_or_else(|| type_err("RegExp String Iterator next called on non-object"))?;
    if vm.heap.header(id).shape != ShapeId::DICT {
        return Err(type_err("incompatible RegExp String Iterator receiver"));
    }
    legacy::hidden_get(vm, id, STATE_KEY)
        .ok_or_else(|| type_err("incompatible RegExp String Iterator receiver"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn match_all_iterator_steps_share_the_result_shape_and_notice_changes() {
        let source = r#"
(() => {
  const out = [];
  const text = "a1 bb22 ccc333";
  const all = [...text.matchAll(/[a-z]+/g)];
  out.push(all.length + ":" + all.map((m) => m[0]).join(","));
  out.push(all[0].index + ":" + String(all[0].done) + ":" + all[0].input);
  const it = text.matchAll(/([0-9]+)/g);
  const first = it.next();
  out.push(Object.keys(first).join(",") + ":" + first.done + ":" + first.value[1]);
  out.push(it.next().value[1] + ":" + it.next().value[1] + ":" + it.next().done);
  const once = /a/[Symbol.matchAll]("aa");
  const one = once.next();
  out.push(one.done + ":" + one.value[0] + ":" + once.next().done);
  out.push([..."ab".matchAll(/(?:)/g)].map((m) => m.index).join(","));
  const saved = RegExp.prototype.exec;
  RegExp.prototype.exec = function (s) { const r = saved.call(this, s); if (r) r[0] = r[0].toUpperCase(); return r };
  out.push([...text.matchAll(/[a-z]+/g)].map((m) => m[0]).join(","));
  RegExp.prototype.exec = saved;
  return out.join("|");
})()
"#;
        assert_eq!(
            crate::eval_fresh(source).expect("matchAll"),
            concat!(
                "3:a,bb,ccc|0:undefined:a1 bb22 ccc333|value,done:false:1|",
                "22:333:true|false:a:true|0,1,2|A,BB,CCC"
            )
        );
    }
}

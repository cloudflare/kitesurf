pub(crate) fn copy_elements(vm: &mut Vm, value: Value) -> Option<Vec<Value>> {
        return Some(Vec::new());
            items
                .iter()
                .all(|item| !item.is_empty())
                .then(|| items.to_vec())
    #[test]
    fn claimed_array_like_length_does_not_preallocate() {
        assert_eq!(
            eval(
                "(() => { const p = new Proxy({length: 4294967295}, {}); try { Reflect.apply(function(){}, null, p); return 'ok' } catch(e) { return e.name + '|' + e.message } })()"
            ),
            "RangeError|array-like is too large"
        );
        assert_eq!(
            eval(
                "(() => { const p = new Proxy({length: 1000000}, { get(t,k,r){ if (k === 'length') return 1000000; throw new Error('stop') } }); try { Reflect.apply(function(){}, null, p); return 'ok' } catch(e) { return e.message } })()"
            ),
            "stop"
        );
    }


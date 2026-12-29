use crate::host::{HostHandle, HostHooks, PropDesc};
    fn host_get_own_prop_desc(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        Ok(None)
    }


#[test]
fn a_non_extensible_page_object_compares_its_host_prototype() {
    let source = "Object.preventExtensions(node);
        const same = Object.setPrototypeOf(node, base) === node;
        let threw = false;
        try { Object.setPrototypeOf(node, null) } catch (e) { threw = e.name === 'TypeError' }
        [same, threw, Reflect.setPrototypeOf(node, base), Reflect.setPrototypeOf(node, null),
         Object.getPrototypeOf(node) === base].join()";
    assert_eq!(
        eval(&mut PrototypeHost::default(), source),
        "true,true,true,false,true"
    );
}

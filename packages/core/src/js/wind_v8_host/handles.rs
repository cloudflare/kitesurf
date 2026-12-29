
    keys: Vec<Rc<str>>,
    key_ids: HashMap<Rc<str>, u32>,
    pub v8_classes: Rc<V8Classes>,
    classes: Rc<V8Classes>,
pub(super) fn global_value(name: &str) -> JsValue {
pub(super) fn prop_of(obj: &JsValue, name: &str) -> JsValue {
            v8_classes: snap.classes,
        let raw = self.pin(value);
        if object_like {
        }
        raw
    }

    fn pin(&mut self, value: &JsValue) -> u32 {
        raw
    }

    // A bound read owns just the receiver/function pair. Interning the function first
    // would leave a second pin with no Wind wrapper to release it during collection.
    pub(crate) fn intern_method(&mut self, receiver: &JsValue, value: &JsValue) -> u32 {
            pairs
        } else {
        };
        let raw = self.pin(value);
        // A page can detach its host prototype, but native calls still need the realm's
        // original receiver. Its handle must not be reused for another object.
        if raw == self.global_handle || slot == 0 || slot >= self.entries.len() {
            if let Some(receiver) = self.method_receivers.remove(&raw) {
        let text: Rc<str> = Rc::from(key);
        self.keys.push(text.clone());
        self.key_ids.insert(text, id);
    // A getter can reenter the bridge and intern another key. Keep the text alive
    // without holding a borrow of Shared or copying its bytes on every access.
    pub(crate) fn fast_key(&self, key_id: u32) -> Option<Rc<str>> {
        let index = (key_id as usize).checked_sub(1)?;
        let key = self.keys.get(index)?;
        crate::js::wind_dom_fastpath::is_fast_key(key).then(|| key.clone())
    }

        match wind::builtins::promise::run_job(vm, host, job) {

#[inline(never)]
        if Heap::is_plain_inline(header) {
            return;
        dispose_complex(heap, id, header, host);
#[inline(never)]
fn dispose_complex<V>(
    heap: &mut Heap,
    id: ObjectId,
    header: &ObjHeader,
    host: &mut dyn HostHooks<V>,
) {
    if let Some(handle) = release_external(heap, id, header) {
        host.on_external_object_swept(handle);
    }
    heap.free_slots(id, header);
    if header.kind == ObjectKind::Host {
        heap.external.remove_wrapper();
        host.on_host_object_swept(header.host_handle());
    }
}


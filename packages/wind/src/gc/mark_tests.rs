        super::prefetch_batch(heap.cells.as_slice(), &clean_batch, proto_a.raw());
        super::prefetch_batch(heap.cells.as_slice(), &mixed_batch, proto_a.raw());
    let _ = super::prefetch_batch(heap.cells.as_slice(), &boundary, proto_a.raw());
    work.wait_for_key(Value::from_object(dirty_leaf), Value::from_object(weak_val));
    super::drain_full_in(&mut heap, &mut work);
    super::drain_full_in(&mut heap, &mut work);
    assert!(heap.cells.len() >= super::MIN_PREFETCH_GRANULES);

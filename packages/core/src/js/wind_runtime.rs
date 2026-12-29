use wind::compiler::bytecode::{ChunkStorage, PicTable, UpvalueDesc};
use wind::vm::Vm;
            let state = vm.promise_state(Value::from_object(promise));
            state.map_or(Value::UNDEFINED, |(_, reason)| reason)
        self.page.vm_mut().evict_chunk(id, store)
        self.page.vm_mut().restore_chunk(id, store)
        let (mut source_texts, mut source_bytes) = (0u64, 0u64);
            let (texts, bytes) = vm.source_stats();
            source_texts += texts as u64;
            source_bytes += bytes as u64;
            for index in 1..=vm.chunks().len() {
                let Some(chunk) = vm.chunks().get(ChunkId::new(raw)) else {
                match chunk.storage() {
                        let ics = std::mem::size_of_val(&*body.ics)
                            + std::mem::size_of_val(body.ic_atoms())
                            + pics;
                        map_bytes += body.span_bytes() as u64;
                            + std::mem::size_of_val(body.handlers());
                        let atoms = std::mem::size_of_val(body.atoms());
                    ChunkStorage::Lazy(_) => {}
                    ChunkStorage::Freed(_) => blocks -= 1,
                "{{\"blocks\":{},\"blocksRun\":{},\"sourceTexts\":{},\"sourceBytes\":{},",
            source_texts,
            source_bytes,
    WindEvalContext::with_host(host, kind).map_err(|error| RuntimeError::from_js(&error))
    pic.len() * (std::mem::size_of::<PicTable>() / 8)
        assert!(!stats.contains("\"sourceTexts\":0,"));
        assert!(!stats.contains("\"sourceBytes\":0,"));

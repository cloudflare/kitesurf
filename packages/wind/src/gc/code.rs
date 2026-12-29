        let is_live = |chunk: ChunkId| reached.is_live(chunk);
                if !frame.resolved && !is_live(frame.chunk) {

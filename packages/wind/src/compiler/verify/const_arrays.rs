    let mut string_consts: Option<crate::small_map::SmallSet<u64>> = None;
        let delta = decode_sjx(word);
        if delta < 0 {
            let mut message = String::with_capacity(56);
            message.push_str(" is not forward");
        jumps_list.push((jump_pc, (jump_pc as i64) + 1 + i64::from(delta)));

        pc += crate::compiler::bytecode::decode::instruction_words(word).max(1);
    members: &mut Vec<ClassMember>,
        let mut seen: Vec<(Atom, bool, u8)> = Vec::new();
                        if proto_unique > 64 || 3 + static_unique > 64 {
                            return false;
                        }
        static_members: &mut Vec<ClassMember>,
        let mut proto_members: Vec<ClassMember> = Vec::new();
        let mut static_members: Vec<ClassMember> = Vec::new();

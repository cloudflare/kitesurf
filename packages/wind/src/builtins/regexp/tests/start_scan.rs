use crate::builtins::regexp_cache::{CompiledRegExp, RegExpMatch, Steps};
    let compiled = CompiledRegExp::compile_with(&pattern_units, Flags(bits), Vec::new())
    let compiled =
        CompiledRegExp::compile_with(&units, Flags(0), Vec::new()).expect("many alternatives");

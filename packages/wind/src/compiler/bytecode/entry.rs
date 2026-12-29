use super::{
};
use crate::value::Value;
    /// The getter pattern that `of` found for this function's code, or `TrivialTag::None`.
    #[inline(always)]
    pub(crate) const fn trivial_tag(self) -> u8 {
        ((self.0 >> TRIVIAL_TAG_SHIFT) & 0b111) as u8
    }

    /// The literal or index the trivial getter pattern reads.
    #[inline(always)]
    pub(crate) const fn trivial_arg(self) -> u16 {
        (self.0 >> TRIVIAL_ARG_SHIFT) as u16
    }

        }
/// The side-effect-free getter pattern a chunk matches, found once when its entry is built
/// and packed into the entry's high bits with a 16-bit argument.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TrivialTag {
    None = 0,
    /// `Prim`: 0 undefined, 1 null, 2 false, 3 true, 4 this.
    Prim = 1,
    /// `Smi`: the argument read as an `i16`.
    Smi = 2,
    /// The primitive constant at the argument's index in the body's constants.
    ConstIdx = 3,
    /// The closure upvalue at the argument's index.
    UpvalIdx = 4,
    /// The own field named by the body IC at the argument's index.
    OwnFieldIc = 5,
}

impl TrivialTag {
    /// Reads a tag back from the entry bits, where an unknown value means `None`.
    #[inline(always)]
    pub(crate) const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Prim,
            2 => Self::Smi,
            3 => Self::ConstIdx,
            4 => Self::UpvalIdx,
            5 => Self::OwnFieldIc,
            _ => Self::None,
        }
    }
}

const TRIVIAL_TAG_SHIFT: u32 = 45;
const TRIVIAL_ARG_SHIFT: u32 = 48;

/// Whether a constant can stand in for running a getter: no object, and not the empty sentinel.
#[inline(always)]
pub(crate) fn is_trivial_const(value: Value) -> bool {
    !value.is_empty() && (value.is_f64() || value.is_i32() || value.is_bool() || value.is_nullish())
}

#[inline(always)]
const fn pack_trivial(tag: TrivialTag, arg: u16) -> u64 {
    ((tag as u64) << TRIVIAL_TAG_SHIFT) | ((arg as u64) << TRIVIAL_ARG_SHIFT)
}

/// Reads the one-to-four-word getter body `body` has, if it returns a primitive, `this`, an
/// upvalue or its receiver's own field without side effects.
fn trivial_bits_of(body: &ChunkBody) -> u64 {
    let code = &body.code[..];
    let Some(&first) = code.first() else {
        return 0;
    };
    if decode_op(first) == Opcode::Return && decode_a(first) == 0 {
        let bx = decode_bx(first);
        if bx == RETURN_UNDEFINED {
            return pack_trivial(TrivialTag::Prim, 0);
        }
        return if bx == 0 {
            pack_trivial(TrivialTag::Prim, 4)
        } else {
            0
        };
    }
    let returns = |at: usize, reg: u8| {
        code.get(at).is_some_and(|&word| {
            decode_op(word) == Opcode::Return && decode_bx(word) == 0 && decode_a(word) == reg
        })
    };
    if returns(1, decode_a(first))
        && let Some(bits) = trivial_load(body, first)
    {
        return bits;
    }
    if code.len() >= 3
        && decode_op(first) == Opcode::LoadPrim
        && decode_bx(first) == 5
        && decode_op(code[1]) == Opcode::GetPropIc
        && decode_b(code[1]) == decode_a(first)
        && returns(2, decode_a(code[1]))
    {
        return pack_trivial(TrivialTag::OwnFieldIc, u16::from(decode_c(code[1])));
    }
    if code.len() >= 4
        && decode_op(first) == Opcode::GetUpval
        && decode_op(code[1]) == Opcode::Ext
        && decode_a(code[1]) == ExtOp::CheckTdz as u8
        && (decode_bx(code[1]) as u8) == decode_a(first)
        && returns(3, decode_a(first))
    {
        return pack_trivial(TrivialTag::UpvalIdx, decode_bx(first));
    }
    0
}

/// Reads the single instruction in front of a `Return` of its own register.
fn trivial_load(body: &ChunkBody, first: u32) -> Option<u64> {
    match decode_op(first) {
        Opcode::LoadSmi => Some(pack_trivial(TrivialTag::Smi, decode_bx(first))),
        Opcode::LoadPrim => match decode_bx(first) {
            0..=3 => Some(pack_trivial(TrivialTag::Prim, decode_bx(first))),
            5 => Some(pack_trivial(TrivialTag::Prim, 4)),
            _ => None,
        },
        Opcode::LoadConst => {
            let index = decode_bx(first);
            let value = *body.consts.get(usize::from(index))?;
            is_trivial_const(value).then(|| pack_trivial(TrivialTag::ConstIdx, index))
        }
        Opcode::GetUpval => Some(pack_trivial(TrivialTag::UpvalIdx, decode_bx(first))),
        Opcode::GetPropIc if decode_b(first) == 0 => Some(pack_trivial(
            TrivialTag::OwnFieldIc,
            u16::from(decode_c(first)),
        )),
        _ => None,
    }
}

    let mut pc = 0usize;
    let mut last = None;
    while pc < code.len() {
        let word = code[pc];
        let width = crate::compiler::bytecode::decode::instruction_words(word);
        if pc + width > code.len() {
        last = Some((pc, word));
        pc += width;
    }
        Opcode::Return => true,
        Opcode::Ext => last_pc + 2 == code.len() && decode_a(word) == ExtOp::Throw as u8,
        _ => false,
    }
fn ends_safely(body: &ChunkBody) -> bool {
    ends_safely_code(&body.code)
}


    #[test]
    fn a_two_word_ext_payload_is_not_a_final_instruction() {
        let body = ChunkBody {
                encode_abc(Opcode::Ext, ExtOp::Nop as u8, 0, 0),
                Opcode::Return as u32,
            ..ChunkBody::default()
        };
        assert!(!ends_safely(&body));
        let throwing = ChunkBody {
            ..ChunkBody::default()
        };
        assert!(ends_safely(&throwing));
    }

    #[test]
    fn trivial_getter_patterns_are_classified_with_the_entry() {
                flags: ChunkFlags(flags),
                max_regs: 8,
                param_count,
                code: code.into_boxed_slice(),
                consts,
                ..ChunkBody::default()
            chunk.enter(Entry::RUNS).expect("code that ends").0
        };
        let ret = |a: u8, bx: u16| encode_abx(Opcode::Return, a, bx);
        let one = |code: Vec<u32>| {
            let entry = make(0, 0, code, Vec::new());
            (entry.trivial_tag(), entry.trivial_arg())
        };
        let prim = TrivialTag::Prim as u8;
        assert_eq!(one(vec![ret(0, RETURN_UNDEFINED)]), (prim, 0));
        assert_eq!(one(vec![ret(0, 0)]), (prim, 4));
        let smi = (-3i16) as u16;
        assert_eq!(
            one(vec![encode_abx(Opcode::LoadSmi, 0, smi), ret(0, 0)]),
            (TrivialTag::Smi as u8, smi)
        );
        let load_prim = |bx: u16| vec![encode_abx(Opcode::LoadPrim, 0, bx), ret(0, 0)];
        assert_eq!(one(load_prim(1)), (prim, 1));
        assert_eq!(one(load_prim(5)), (prim, 4));
        assert_eq!(one(load_prim(4)), (TrivialTag::None as u8, 0));
        let const_getter = make(
            0,
            0,
            vec![encode_abx(Opcode::LoadConst, 0, 0), ret(0, 0)],
            vec![Value::from_i32(7)],
        );
        assert_eq!(
            (const_getter.trivial_tag(), const_getter.trivial_arg()),
            (TrivialTag::ConstIdx as u8, 0)
        );
        let empty_const = make(
            0,
            0,
            vec![encode_abx(Opcode::LoadConst, 0, 0), ret(0, 0)],
            vec![Value::EMPTY],
        );
        assert_eq!(empty_const.trivial_tag(), TrivialTag::None as u8);
            0,
            0,
            vec![
                encode_abx(Opcode::LoadPrim, 0, 5),
                encode_abc(Opcode::GetPropIc, 1, 0, 2),
                ret(1, 0),
            ],
            Vec::new(),
        );
        assert_eq!(
            (field.trivial_tag(), field.trivial_arg()),
            (TrivialTag::OwnFieldIc as u8, 2)
        );
            0,
            0,
            vec![encode_abx(Opcode::GetUpval, 0, 1), ret(0, 0)],
            Vec::new(),
        );
        assert_eq!(
            (upval.trivial_tag(), upval.trivial_arg()),
            (TrivialTag::UpvalIdx as u8, 1)
        );
            0,
            0,
            vec![
                encode_abx(Opcode::GetUpval, 0, 1),
                encode_abx(Opcode::Ext, ExtOp::CheckTdz as u8, 0),
                0,
                ret(0, 0),
            ],
            Vec::new(),
        );
        assert_eq!(
            (tdz.trivial_tag(), tdz.trivial_arg()),
            (TrivialTag::UpvalIdx as u8, 1)
        );
        let none = TrivialTag::None as u8;
        assert_eq!(make(0, 1, vec![ret(0, 0)], Vec::new()).trivial_tag(), none);
        let generator = make(ChunkFlags::GENERATOR, 0, vec![ret(0, 0)], Vec::new());
        assert_eq!(generator.trivial_tag(), none);
    }

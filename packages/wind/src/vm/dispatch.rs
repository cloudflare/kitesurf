// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
};
use crate::host::HostHooks;
use crate::value::Value;
use super::dispatch_cold::{
    BackEdges, BackwardOutcome, CompareVerdict, Pin, Resume, backward_slow, compare_fast, fast_add,
};
pub(super) use super::dispatch_cold::bool_value;

impl Vm {
    /// Runs bytecode from the top frame until return, exception, or tier-up.
    /// Runs the loop, following plain calls and returns. `None` means restart in the top frame.
        };

        loop {
            let ipc = pc;
                    // Moves often come in rows, so the next one runs without a new dispatch.
                    let mut word = word;
                    loop {
                        word = unsafe { *pc };
                        if word as u8 != number::Mov {
                            break;
                        }
                        pc = pc.wrapping_add(1);
                    }
                }
                }
                }
                        1 => Value::NULL,
                        2 => Value::FALSE,
                        3 => Value::TRUE,
                        4 => Value::EMPTY,
                        _ => Value::UNDEFINED,
                    };
                }
                number::BitAnd => bit_arm!(BitAnd, self, host, pin, word, ipc, pc),
                number::BitOr => bit_arm!(BitOr, self, host, pin, word, ipc, pc),
                number::BitXor => bit_arm!(BitXor, self, host, pin, word, ipc, pc),
                number::Shl => bit_arm!(Shl, self, host, pin, word, ipc, pc),
                number::Shr => bit_arm!(Shr, self, host, pin, word, ipc, pc),
                number::Ushr => bit_arm!(Ushr, self, host, pin, word, ipc, pc),
                    if let Some(value) = fast_add(left, right) {
                    } else {
                    }
                }
                    if let Some(value) = fast_sub(left, right) {
                    } else {
                    }
                }
                    if let Some(value) = fast_mul(left, right) {
                    } else {
                    }
                }
                    } else {
                    }
                }
                    if let Some(value) = fast_mod_value(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                }
                    } else {
                    }
                }

                    if source.is_i32() {
                        let value = source.as_i32_unchecked();
                        let result = if value == i32::MIN {
                            Value::from_f64(2_147_483_648.0)
                        } else if value == 0 {
                            Value::from_f64(-0.0)
                        } else {
                            Value::from_i32(-value)
                        };
                    } else if source.is_f64() {
                        let result = Value::from_f64(-source.as_f64_unchecked());
                    } else {
                    }
                }
                    let value = bool_value(!super::ops::to_boolean(self, source));
                }
                }
                number::Lt => ordered_arm!(Lt, self, host, pin, word, ipc, pc),
                number::Le => ordered_arm!(Le, self, host, pin, word, ipc, pc),
                }
                    if !super::ops::to_boolean(self, value) {
                    }
                }
                    if super::ops::to_boolean(self, value) {
                    }
                }
                }
                }
                    let a = decode_a(word);
                    if !equal {
                    }
                }
                            continue;
                        }
                    }
                }
                        continue;
                    }
                }
                    } else {
                    }
                }
                    let stored = fast_set_elem(self, target, key, value)
                    }
                }
                }
                    }
                }
                    }
                }
                }
                }
                    if let Some(callee_id) = callee.as_object()
                    {
                    }
                }
                    }
                    }
                }
                }
                number::BitAndImm => bit_imm!(BitAnd, self, host, pin, word, ipc, pc),
                number::BitOrImm => bit_imm!(BitOr, self, host, pin, word, ipc, pc),
                number::BitXorImm => bit_imm!(BitXor, self, host, pin, word, ipc, pc),
                number::ShlImm => bit_imm!(Shl, self, host, pin, word, ipc, pc),
                number::ShrImm => bit_imm!(Shr, self, host, pin, word, ipc, pc),
                number::UshrImm => bit_imm!(Ushr, self, host, pin, word, ipc, pc),
                    if let Some(value) = fast_mul_imm(left, imm) {
                    } else {
                    }
                }
                    let (left, right) = if sub & BINARY_CONST_LEFT != 0 {
                        (constant, operand)
                    } else {
                        (operand, constant)
                    };
                    let spec = BinaryConstOp::from_u8(sub & !BINARY_CONST_LEFT)
                        .unwrap_or(BinaryConstOp::Add);
                    if let Some(value) = fast_binary_const(spec, left, right) {
                    } else {
                    }
                }
                    let a = decode_a(word);
                    let imm = i32::from(decode_imm8(word));
                    let delta = super::sign_extend_24(payload) as i32;
                    } else {
                    }
                }
                }
                }
                    let imm = Value::from_i32(i32::from(decode_bx(word)));
                    let delta = super::sign_extend_24(payload) as i32;
                    if !equal {
                    }
                }
                            && match equals_constant(self, left, right) {
                            });
                }
            }
        }
    }
}

const _: () = assert!(PrimKind::This as u16 == 5);

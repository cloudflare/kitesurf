// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use super::Vm;
use super::ext::{Step, read_reg, set_dest};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::SmallMap;


}

    declared: SmallMap<(ChunkId, u32), Declared>,
}

    #[optimize(size)]
    instr_pc: u32,
    #[optimize(size)]
    #[optimize(size)]
    #[optimize(size)]
    #[optimize(size)]
        }
        }
    }

    #[optimize(size)]
        }
    }
}

#[optimize(size)]
    };
}

#[optimize(size)]
}

#[optimize(size)]
}

#[optimize(size)]
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
}

#[optimize(size)]
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    if flags.is_accessor() {
        }
    }
}

#[optimize(size)]
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    value: Value,
}

#[optimize(size)]
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    value: Value,
    if flags.is_accessor() {
        }
    }
    }
}

#[optimize(size)]
}

#[optimize(size)]
        .as_object()
    }
}

#[optimize(size)]
    }
}

#[optimize(size)]
    vm: &mut Vm,
    instr_pc: u32,
) -> Step {
    if op == ExtOp::CreatePrivateKey {
        let value = create_key(vm, instr_pc)?;
        set_dest(vm, base + usize::from(arg0 as u8), value);
        return Ok(ExtOutcome::Continue);
    }
    let value = with_key(vm, host, op, payload, base).map_err(|failure| {
        let verb = match op {
            ExtOp::SetPrivateKey => Verb::Write,
            ExtOp::HasPrivateKey => Verb::Has,
            _ => Verb::Read,
        };
        let target = read_reg(vm, base, payload as u8);
        named(vm, instr_pc, failure, verb, target)
    })?;
    if let Some(value) = value {
        set_dest(vm, base + usize::from(arg0 as u8), value);
    }
    Ok(ExtOutcome::Continue)
}

#[optimize(size)]
    vm: &mut Vm,
        let index = usize::from(key);
        let site = chunk
            .and_then(|chunk| PrivateSite::of(load_ic(vm, chunk, index)?, chunk, index, 0))
            .ok_or_else(|| internal("missing private cache"))?;
        let cache = site.cache;
        let own = matches!(cache.kind(), IcKind::OwnInline | IcKind::OwnOverflow);
        let id = object.as_object();
        if own && id.is_some_and(|id| vm.heap.shape_of(id) == cache.shape) {
            return Ok(Some(Value::TRUE));
        }
        let key = site.key(vm)?;
        let found = members::finds_private(vm, object, key)?;
        if let Some(id) = id.filter(|_| found) {
            site.remember(vm, id, key);
        }
        return Ok(Some(bool_value(found)));
        }
        ExtOp::SetPrivateKey => members::assign_private(vm, host, object, key, value).map(|_| None),
        }
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn internal(message: &'static str) -> JsError {
    crate::error::error(ErrorKind::InternalError, message)
}

#[optimize(size)]
#[optimize(size)]

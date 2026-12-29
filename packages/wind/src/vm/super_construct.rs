// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `super(...)` in a constructor, and in the arrows and direct evals inside one.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

use super::call_cold::{fail, rooted_construct};
use super::ext::error_outcome;
use super::frame::{FRAME_HAS_COLD, FRAME_IS_CONSTRUCT};

pub(crate) fn super_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Value, JsError> {
        return fail("no super constructor");
    };
        .filter(|value| !value.is_undefined())
    };
    let args = if forwarded.is_empty() {
        args
    } else {
        &forwarded
    };
    }
        *slot = value;
    }
    // The constructor sets the fields itself after its own `super()`, but not after this one.
    {
        let root = vm.enter_roots();
        vm.root_temp(value);
        let result = vm.call_value(init, value, &[], host);
        vm.exit_roots(root);
        result?;
    }
    Ok(value)
}
/// The function that sets the fields of instances of the class with this constructor. It belongs
/// to that class alone: a subclass from another script has its own under the same name.
    let home = upvalue::closure_home(vm, constructor)?;
}

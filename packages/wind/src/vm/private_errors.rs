use crate::error::{ErrorKind, JsError, error, error_parts, error_wrap};
        PrivateFailure::Fault(fault) => {
            error(ErrorKind::TypeError, present_fault_text(fault, verb))
        }
    fault_error(vm, instr_pc, fault, verb, target)
fn fault_error(
) -> JsError {
        (Verb::Read, PrivateFault::NoBrand, Some(name)) => error_wrap(
            ErrorKind::TypeError,
            "Cannot read private member ",
            &name,
            " from an object whose class did not declare it",
        (Verb::Write, PrivateFault::NoBrand, Some(name)) => error_wrap(
            ErrorKind::TypeError,
            "Cannot write private member ",
            &name,
            " to an object whose class did not declare it",
        (Verb::Read, PrivateFault::NoGetter, Some(name)) => error_wrap(
            ErrorKind::TypeError,
            "'",
            &name,
            "' was defined without a getter",
        ),
        (Verb::Write, PrivateFault::NoSetter, Some(name)) => error_wrap(
            ErrorKind::TypeError,
            "'",
            &name,
            "' was defined without a setter",
        (Verb::Write, PrivateFault::NotWritable, Some(name)) => error_wrap(
            ErrorKind::TypeError,
            "Private method '",
            &name,
            "' is not writable",
        (Verb::Has, PrivateFault::NoBrand, Some(name)) => {
            let text = value_text(vm, target);
            error_parts(
                ErrorKind::TypeError,
                &[
                    "Cannot use 'in' operator to search for '",
                    name.as_str(),
                    "' in ",
                    text.as_str(),
                ],
            )
        }
        (Verb::Has, PrivateFault::NoBrand, None) => {
            let text = value_text(vm, target);
            error_wrap(
                ErrorKind::TypeError,
                "Cannot use 'in' operator to search for a private name in ",
                &text,
                "",
            )
        }
        (verb, fault, _) => error(ErrorKind::TypeError, present_fault_text(fault, verb)),
    let raw = atoms.resolve(atom).unwrap_or("").trim_start_matches('#');
    let mut text = String::with_capacity(raw.len() + 1);
    text.push('#');
    text.push_str(raw);
    text

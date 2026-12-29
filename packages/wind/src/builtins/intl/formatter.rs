/// Reads `localeMatcher`, which no formatter keeps, where the spec reads it.
#[optimize(size)]
pub(super) fn locale_matcher(vm: &mut Vm, host: Host<'_>, options: Option<Value>) -> R<()> {
    let _ = choice(vm, host, options, "localeMatcher", &["lookup", "best fit"])?;
    Ok(())
}

/// How one field of a formatter state is written to its text and read back.
pub(super) trait StateField: Sized {
    fn write(&self) -> String;
    fn read(text: &str) -> Self;
}
impl StateField for String {
    fn write(&self) -> String {
        self.clone()
    }
    fn read(text: &str) -> Self {
        text.to_owned()
    }
}
impl StateField for &'static str {
    fn write(&self) -> String {
        (*self).to_owned()
    }
    fn read(text: &str) -> Self {
        word(text)
    }
}
impl StateField for bool {
    fn write(&self) -> String {
        self.to_string()
    }
    fn read(text: &str) -> Self {
        text == "true"
    }
}
impl StateField for u32 {
    fn write(&self) -> String {
        self.to_string()
    }
    fn read(text: &str) -> Self {
        text.parse().unwrap_or(0)
    }
}

/// Generates `encode` and `decode` for a formatter state from a table of its fields.
/// Each field names its path in `self`, and `build` makes the value from the read fields.
macro_rules! state_fields {
    ($name:ident { $($field:ident : $type:ty = $($part:ident).+),+ $(,)? } build $build:expr) => {
        impl $name {
                $(
                    let value = <$type as $crate::builtins::intl::formatter::StateField>::write(
                        &self.$($part).+,
                    );
                    parts.push(value);
                )+
                join_fields(&parts)
            }
            fn decode(text: &str) -> Self {
                let fields = split_fields(text);
                let mut index = 0usize;
                let mut next = || {
                    index += 1;
                    value
                };
                $(
                    let $field = <$type as $crate::builtins::intl::formatter::StateField>::read(
                        next(),
                    );
                )+
                $build
            }
        }
    };
}
pub(super) use state_fields;


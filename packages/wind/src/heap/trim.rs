#[optimize(size)]
#[optimize(size)]
#[optimize(size)]
#[inline(never)]
    #[cold]
    #[inline(never)]
    #[optimize(size)]
        trim_list(&mut self.key_strings);
    /// The memory of all lists that grow with the number of objects, in use or not.
            + self.key_strings.capacity() * size_of::<crate::value::StringId>()

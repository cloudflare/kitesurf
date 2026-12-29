/// State of a function that the engine creates for one promise operation or module.
    /// The `import.meta.resolve` of the module at the URL `referrer`.
    ResolveUrl {
        referrer: Value,
    },
            Self::ResolveUrl { referrer } => visit(referrer),
            Self::Combinator { values, target, .. } => {

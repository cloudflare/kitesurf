    proto_members: Vec<ResolvedMember>,
    static_members: Vec<ResolvedMember>,
) -> Result<Vec<ResolvedMember>, JsError> {
    let mut fixed: Vec<FixedSlot> = Vec::new();
    if !call_cold::value_is_constructor(vm, heritage)? {
    let mut ctor_values: SmallVec<[Value; 8]> = SmallVec::new();

use crate::heap::{DenseView, ElementsKind, FLAG_CALLABLE, ObjHeader, ObjectKind};
                a[slot].plan = build_shape_plan(s, ctx);
    pub(super) fn check_callable_omitted(
        &mut self,
        h: &ObjHeader,
        ctx: &Ctx<'_>,
    ) -> Result<(), FastError> {
        if is_exotic(h)
            || has_own(ctx.heap, h, Atom::TO_JSON)
            || !self.is_plain_proto(ctx.heap, h.proto)
            self.out.check()?;
            self.write_scalar_fast(value, ctx, depth)?;
    #[cfg_attr(not(debug_assertions), inline(always))]
        let (op, ap, opp, app) = (
            self.object_proto,
            self.array_proto,
            self.object_proto_plain,
            self.array_proto_plain,
        );
            let Some(dense) = kind.and_then(ElementsKind::as_dense) else {
                if kind.is_some() {
                    return Err(FastError::Fallback);
                }
                self.out.push_ascii(b"[]");
            };
            let items = match dense {
                DenseView::Empty => {
                    self.out.push_ascii(b"[]");
                    return Ok(None);
                }
                DenseView::I32(items) => {
                    self.write_i32_array(items, d + 1);
                    return Ok(None);
                }
                DenseView::F64(items) => {
                    self.write_f64_array(items, d + 1);
                    return Ok(None);
                }
                DenseView::Values(items) => items,
        let (ap, app) = (self.array_proto, self.array_proto_plain);
            fast_try!(self, pushed, self.write_scalar_fast(value, ctx, d));
        self.out.check()?;
                        Self::populate_missed_shapes(ls, &ms, ctx);
                Self::populate_missed_shapes(ls, &ms, ctx);
        if !self.indent.is_empty() {
        let (op, opp) = (self.object_proto, self.object_proto_plain);
            ls[slot].plan = build_shape_plan(h.shape, c);
                    Self::populate_missed_shapes(ls, &ms, c);
                self.out.check()?;
                    Self::populate_missed_shapes(ls, &ms, c);
        let (op, opp) = (self.object_proto, self.object_proto_plain);
                arr[slot].plan = build_shape_plan(h.shape, ctx);

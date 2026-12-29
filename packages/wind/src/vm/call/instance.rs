use crate::value::{ObjectId, ShapeId, Value};

    /// The heap moves while it grows, and a constructor must not look for the variables it
    /// captured in the old place.
    #[test]
    fn constructors_find_captured_variables_while_the_heap_grows() {
        // The gc_zeal build collects before every allocation, so many objects take minutes there.
        let count = if cfg!(feature = "gc_zeal") {
            300
        } else {
            100_000
        };
        let source = "(() => {
            const make = (k) => function C() { this.a = k };
            const C = make(7), keep = [];
            for (let i = 0; i < COUNT; i++) keep.push(new C());
            return keep.every((object) => object.a === 7);
        })()"
            .replace("COUNT", &count.to_string());
        assert_eq!(crate::eval_fresh(&source).expect("run"), "true");
    }
        // A getter-only accessor stays in the shape, so both named properties have room.
            2,

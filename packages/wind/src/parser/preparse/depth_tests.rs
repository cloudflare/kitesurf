            if shape.name == "unary" {
                for engine in [&mut eager, &mut forced] {
                    assert_eq!(
                        engine
                            .eval_script(&format!("{deep_src} wrap()"))
                            .expect(shape.name),
                        shape.expected,
                        "deep {}",
                        shape.name
                    );
                }
                continue;
            }
        let unary_ok = format!("function f() {{ return {}1; }} f()", "!".repeat(5000));
        let exp_ok = format!("function f() {{ return {}1; }}", "1 ** ".repeat(5000));
            if shape.name == "unary" {
                assert_eq!(
                    eager.eval_script(&deep_script).expect(shape.name),
                    "undefined"
                );
                assert_eq!(
                    lazy.eval_script(&deep_script).expect(shape.name),
                    "undefined"
                );
                continue;
            }

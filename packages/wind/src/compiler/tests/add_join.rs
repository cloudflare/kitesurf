            r#"(() => { let s = "a".repeat(1 << 20); for (let i = 0; i < 8; i++) s = s + s; try { return String((s + "x" + s).length); } catch (e) { return e.name; } })()"#,

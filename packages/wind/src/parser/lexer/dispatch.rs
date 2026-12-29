                let id = lexer.next_token().expect("ident");
                let op = lexer.next_token().expect("punct");
                let num = lexer.next_token().expect("num");
            let tok = Lexer::new(esc).next_token().expect(esc);
            let tok = Lexer::new(uni).next_token().expect(uni);
        let t1 = lexer.next_token().expect("ident before utf8 string");
        let t2 = lexer.next_token().expect("utf8 string");
            Lexer::new("this").next_token().expect("this").kind,
            Lexer::new("true").next_token().expect("true").kind,
                Lexer::new(non_kw).next_token().expect(non_kw).kind,
            let tok = lexer.next_token().expect(&s);
            let tok = lexer.next_token().expect(src);
            Lexer::new("0n").next_token().expect("0n").kind,

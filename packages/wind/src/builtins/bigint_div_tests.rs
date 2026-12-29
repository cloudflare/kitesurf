        assert_eq!(try_rem(scratch, &x, &y).unwrap(), &x % &y, "rem {x} % {y}");
        assert_eq!(try_div(scratch, &x, &y).unwrap(), &x / &y, "div {x} / {y}");
    let dirty = try_mul_mod_fast(&mut scratch, &dirty_x, &dirty_y, &dirty_m, 0, 0, false)
        .unwrap()
            let got = try_mul_mod_fast(&mut scratch, &x, &y, &m, m_id, 1, false).unwrap();
            let got_sq = try_mul_mod_fast(&mut scratch, &x, &x, &m, m_id, 1, true).unwrap();
            let rem = try_rem_fast(&mut scratch, &x, &y, y_id, 1)
                .unwrap()
                .unwrap_or_else(|| x.clone());
            assert_eq!(
                try_div_fast(&mut scratch, &x, &y, y_id, 1).unwrap(),
                &x / &y,
                "div {n}"
            );
                let rem = try_rem_fast(&mut scratch, &x, &y, m_id, 1)
                    .unwrap()
                    .unwrap_or_else(|| x.clone());
                    try_div_fast(&mut scratch, &x, &y, m_id, 1).unwrap(),
            let got = try_mul_mod_fast(&mut scratch, &x, rhs, &m, m_id, 1, same)
                .unwrap()
                .expect("zero limbs mul_mod");
        let rem = try_rem_fast(&mut scratch, &xd, &y, y_id, 1)
            .unwrap()
            .unwrap_or_else(|| xd.clone());
            try_div_fast(&mut scratch, &xd, &y, y_id, 1).unwrap(),
        let got = try_rem_fast(&mut scratch, &x, m, id, gc)
            .unwrap()
            .unwrap_or_else(|| x.clone());

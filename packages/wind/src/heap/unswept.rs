use crate::branchless::branchless_lower_bound;
        class.is_some_and(|c| {
            let (front, back) = u.pages[c.index()].as_slices();
            let index = branchless_lower_bound(front, page, |&p| p);
            if front.get(index) == Some(&page) {
                return true;
            }
            index == front.len() && {
                let back_index = branchless_lower_bound(back, page, |&p| p);
                back.get(back_index) == Some(&page)
            }
        })

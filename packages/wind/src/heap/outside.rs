        if granule == 0 || granule >= (1 << 28) || size >= 16 {
            return None;
        }

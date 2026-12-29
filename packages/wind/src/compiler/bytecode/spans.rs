        let mut remaining = self.len();
        while remaining > 0 {
            let Some(count) = reader.step_limited(remaining) else {
                break;
            };
            remaining -= count;
    /// Checks the runs and checkpoints before anything unpacks or searches them.
        let mut reader = self.reader();
        let mut remaining = self.len();
        while remaining > 0 {
            let Some(count) = reader.step_limited(remaining) else {
                return Err("invalid span runs");
            };
            remaining -= count;
        }
        if reader.next != self.runs.len() {
            return Err("trailing span run bytes");
        }
            return Err("too many span checkpoints");
        }
        let (mut word, mut byte) = (0u32, 0u32);
            if checkpoint.word as usize > self.len()
                || checkpoint.byte as usize >= self.runs.len()
                || checkpoint.word < word
                || checkpoint.byte < byte
            {
                return Err("invalid span checkpoint");
            }
            (word, byte) = (checkpoint.word, checkpoint.byte);
        }
        Ok(())
    }

        let count = usize::try_from(count).ok()?;
        let length = u32::try_from(self.read_number()?).ok()?;
        self.length = length;
        self.end = self.end.checked_add(count)?;
        Some(count)
    /// Like `step`, but refuses a run that is empty or longer than `max`.
        let head = self.read_number()?;
        let count = match head & MANY_WORDS {
            MANY_WORDS => self.read_number()?,
            fewer => fewer + 1,
        };
        if count == 0 || count > max as u64 {
            return None;
        }
        let count = count as usize;
        self.length = u32::try_from(self.read_number()?).ok()?;
        self.start = self.start.wrapping_add(unzigzag((head >> 2) as u32));
        self.first = self.end;
        self.end = self.end.checked_add(count)?;
        Some(count)
    }


#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Plic {
    priority: Vec<u8>,
    pending: Vec<u32>,
    active: Vec<u32>,
    level: Vec<u32>,
    enable: [Vec<u32>; 2],
    threshold: [u8; 2],
}

impl Plic {
    fn valid_word(&self, word: usize) -> u32 {
        let remaining = self.priority.len().saturating_sub(word * 32).min(32);
        let mut valid = if remaining == 32 {
            u32::MAX
        } else {
            (1u32 << remaining) - 1
        };
        if word == 0 {
            valid &= !1;
        }
        valid
    }

    fn valid_bits(&self, bits: &[u32]) -> bool {
        bits.iter()
            .enumerate()
            .all(|(word, &bits)| bits & !self.valid_word(word) == 0)
    }

    fn state_valid(&self) -> bool {
        self.priority.first() == Some(&0)
            && self.priority.iter().all(|&priority| priority <= 7)
            && self.threshold.iter().all(|&threshold| threshold <= 7)
            && self
                .pending
                .iter()
                .zip(&self.active)
                .all(|(&pending, &active)| pending & active == 0)
            && self.valid_bits(&self.pending)
            && self.valid_bits(&self.active)
            && self.valid_bits(&self.level)
            && self.enable.iter().all(|enable| self.valid_bits(enable))
    }

    pub(super) fn restore(&mut self, saved: Self) -> Result<(), String> {
        let words = self.pending.len();
        if saved.priority.len() != self.priority.len()
            || saved.pending.len() != words
            || saved.active.len() != words
            || saved.level.len() != words
            || saved.enable.iter().any(|v| v.len() != words)
        {
            return Err("PLIC checkpoint geometry mismatch".into());
        }
        if !saved.state_valid() {
            return Err("invalid PLIC checkpoint state".into());
        }
        *self = saved;
        Ok(())
    }

    pub fn new(sources: u32) -> Self {
        let words = vec![0; (sources as usize + 1).div_ceil(32)];
        Self {
            priority: vec![0; sources as usize + 1],
            pending: words.clone(),
            active: words.clone(),
            level: words.clone(),
            enable: [words.clone(), words],
            threshold: [0; 2],
        }
    }

    pub fn input(&mut self, id: u32, high: bool) {
        let index = (id / 32) as usize;
        let bit = 1 << (id % 32);
        if high {
            self.level[index] |= bit;
            self.pending[index] |= bit & !self.active[index];
        } else {
            self.level[index] &= !bit;
        }
    }

    fn best(&self, context: usize) -> (usize, u8) {
        let mut best = (0, 0);
        for (word, (pending, enabled)) in self.pending.iter().zip(&self.enable[context]).enumerate()
        {
            let mut candidates = pending & enabled;
            while candidates != 0 {
                let id = word * 32 + candidates.trailing_zeros() as usize;
                let priority = self.priority[id];
                if priority > best.1 {
                    best = (id, priority);
                }
                candidates &= candidates - 1;
            }
        }
        best
    }

    pub fn interrupts(&self) -> u64 {
        (u64::from(self.best(0).1 > self.threshold[0]) << 11)
            | (u64::from(self.best(1).1 > self.threshold[1]) << 9)
    }

    pub fn access(&mut self, addr: usize, write: Option<u32>) -> u32 {
        if addr < 0x1000 {
            let id = addr / 4;
            if id != 0
                && let Some(priority) = self.priority.get_mut(id)
            {
                if let Some(value) = write {
                    *priority = (value & 7) as u8;
                }
                return u32::from(*priority);
            }
        } else if (0x1000..0x1080).contains(&addr) {
            return self.pending.get((addr - 0x1000) / 4).copied().unwrap_or(0);
        } else if (0x2000..0x2100).contains(&addr) {
            let context = (addr - 0x2000) / 0x80;
            let word = (addr % 0x80) / 4;
            if let Some(enable) = self.enable[context].get_mut(word) {
                if let Some(value) = write {
                    let count = (self.priority.len() - word * 32).min(32);
                    let valid = u32::MAX >> (32 - count);
                    *enable = value & valid & !u32::from(word == 0);
                }
                return *enable;
            }
        } else if (0x20_0000..0x20_2000).contains(&addr) {
            let context = (addr - 0x20_0000) / 0x1000;
            match (addr % 0x1000, write) {
                (0, value) => {
                    if let Some(value) = value {
                        self.threshold[context] = (value & 7) as u8;
                    }
                    return u32::from(self.threshold[context]);
                }
                (4, None) => {
                    let (id, _) = self.best(context);
                    if id != 0 {
                        let bit = 1 << (id % 32);
                        self.active[id / 32] |= bit;
                        self.pending[id / 32] &= !bit;
                    }
                    return id as u32;
                }
                (4, Some(id)) if (1..self.priority.len() as u32).contains(&id) => {
                    let word = (id / 32) as usize;
                    let bit = 1 << (id % 32);
                    if self.active[word] & bit != 0 {
                        self.active[word] &= !bit;
                        self.pending[word] |= self.level[word] & bit;
                    }
                }
                _ => (),
            }
        }
        0
    }
}

use super::{AccessKind, Privilege};

const ADDRESS_MASK: u64 = (1 << 54) - 1;
const LOCK: u8 = 0x80;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Pmp {
    addresses: [u64; 16],
    config: [u8; 16],
}

impl Pmp {
    fn writable_config(byte: u8) -> u8 {
        byte & if byte & 1 == 0 { 0x9d } else { 0x9f }
    }

    pub(super) fn checkpoint_ready(&self) -> bool {
        self.addresses.iter().all(|addr| addr & !ADDRESS_MASK == 0)
            && self
                .config
                .iter()
                .all(|&cfg| cfg == Self::writable_config(cfg))
    }

    pub(super) fn read(&self, csr: u32) -> Option<u64> {
        match csr {
            0x3a0 | 0x3a2 => {
                let first = ((csr - 0x3a0) * 4) as usize;
                Some(u64::from_le_bytes(
                    self.config[first..first + 8].try_into().unwrap(),
                ))
            }
            0x3b0..=0x3bf => Some(self.addresses[(csr - 0x3b0) as usize]),
            _ => None,
        }
    }

    pub(super) fn write(&mut self, csr: u32, value: u64) {
        match csr {
            0x3a0 | 0x3a2 => {
                let first = ((csr - 0x3a0) * 4) as usize;
                for (index, byte) in value.to_le_bytes().into_iter().enumerate() {
                    let cfg = &mut self.config[first + index];
                    if *cfg & LOCK == 0 {
                        *cfg = Self::writable_config(byte);
                    }
                }
            }
            0x3b0..=0x3bf => {
                let index = (csr - 0x3b0) as usize;
                let locked_tor = self
                    .config
                    .get(index + 1)
                    .is_some_and(|next| next & 0x98 == 0x88);
                if self.config[index] & LOCK == 0 && !locked_tor {
                    self.addresses[index] = value & ADDRESS_MASK;
                }
            }
            _ => unreachable!(),
        }
    }

    pub(super) fn permits(
        &self,
        mode: Privilege,
        kind: AccessKind,
        start: u64,
        size: usize,
    ) -> bool {
        let Some(end) = start.checked_add(size as u64) else {
            return false;
        };
        if size == 0 || end > 1 << 56 {
            return false;
        }
        let mut previous = 0;
        for (&encoded, &cfg) in self.addresses.iter().zip(&self.config) {
            let base = encoded << 2;
            let range = match (cfg >> 3) & 3 {
                1 => previous..base,
                2 => base..base + 4,
                3 => {
                    let size = 8u64 << encoded.trailing_ones();
                    let aligned = base & !(size - 1);
                    aligned..aligned + size
                }
                _ => 0..0,
            };
            previous = base;
            if !range.is_empty() && start < range.end && range.start < end {
                let perm = match kind {
                    AccessKind::Read => 1,
                    AccessKind::Write => 2,
                    AccessKind::Fetch => 4,
                };
                return range.start <= start
                    && end <= range.end
                    && ((mode == Privilege::Machine && cfg & LOCK == 0) || cfg & perm != 0);
            }
        }
        mode == Privilege::Machine
    }
}

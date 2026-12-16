use super::{GuestMemory, PhysicalAddress};
use std::{
    io::{self, ErrorKind::InvalidData},
    ops::Range,
};
use virtio_bindings::{virtio_mmio::VIRTIO_MMIO_INT_VRING, virtio_ring::*};

pub(super) const MAX: u32 = 128;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Queue {
    pub size: u32,
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
    pub ready: bool,
    next: u16,
}

#[derive(Default)]
pub(super) struct Chain {
    pub readable: Vec<Range<u64>>,
    pub writable: Vec<Range<u64>>,
}

fn read<const N: usize>(memory: &dyn GuestMemory, addr: u64) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    memory.read(PhysicalAddress(addr), &mut bytes)?;
    Ok(bytes)
}

impl Queue {
    pub(super) fn reset(&mut self) {
        self.next = 0;
    }

    pub fn valid(&self, contains: impl Fn(u64, u64) -> bool) -> bool {
        let n = u64::from(self.size);
        let mut regions = [
            (self.desc, 16, n * 16),
            (self.avail, 2, 4 + n * 2),
            (self.used, 4, 4 + n * 8),
        ];
        regions.sort_unstable_by_key(|region| region.0);
        let mut previous_end = 0;
        self.size.is_power_of_two()
            && self.size <= MAX
            && regions.into_iter().all(|(base, align, len)| {
                let Some(end) = base.checked_add(len) else {
                    return false;
                };
                let valid =
                    base >= previous_end && base.is_multiple_of(align) && contains(base, len);
                previous_end = end;
                valid
            })
    }

    fn chain(&self, memory: &dyn GuestMemory, mut index: u16) -> io::Result<Chain> {
        let mut chain = Chain::default();
        for _ in 0..self.size {
            if u32::from(index) >= self.size {
                return Err(InvalidData.into());
            }
            let entry = read::<16>(memory, self.desc + 16 * u64::from(index))?;
            let addr = u64::from_le_bytes(entry[..8].try_into().unwrap());
            let len = u32::from_le_bytes(entry[8..12].try_into().unwrap());
            let flags = u32::from(u16::from_le_bytes(entry[12..14].try_into().unwrap()));
            let span = addr..addr.checked_add(len.into()).ok_or(InvalidData)?;
            if flags & VRING_DESC_F_INDIRECT != 0
                || len == 0
                || !memory.contains(PhysicalAddress(addr), len.into())
            {
                return Err(InvalidData.into());
            }
            if flags & VRING_DESC_F_WRITE != 0 {
                chain.writable.push(span);
            } else if chain.writable.is_empty() {
                chain.readable.push(span);
            } else {
                return Err(InvalidData.into());
            }
            if flags & VRING_DESC_F_NEXT == 0 {
                return Ok(chain);
            }
            index = u16::from_le_bytes(entry[14..].try_into().unwrap());
        }
        Err(InvalidData.into())
    }

    pub fn process(
        &mut self,
        memory: &mut dyn GuestMemory,
        interrupt: &mut u32,
        mut execute: impl FnMut(&mut Chain, &mut dyn GuestMemory) -> io::Result<u32>,
    ) -> io::Result<()> {
        let end = u16::from_le_bytes(read(memory, self.avail + 2)?);
        if u32::from(end.wrapping_sub(self.next)) > self.size {
            return Err(InvalidData.into());
        }
        while self.next != end {
            let slot = u64::from(self.next) % u64::from(self.size);
            let head = u16::from_le_bytes(read(memory, self.avail + 4 + slot * 2)?);
            let mut chain = self.chain(memory, head)?;
            let len = execute(&mut chain, memory)?;
            let mut entry = [0; 8];
            entry[..4].copy_from_slice(&u32::from(head).to_le_bytes());
            entry[4..].copy_from_slice(&len.to_le_bytes());
            memory.write(PhysicalAddress(self.used + 4 + slot * 8), &entry)?;
            let next = self.next.wrapping_add(1);
            memory.write(PhysicalAddress(self.used + 2), &next.to_le_bytes())?;
            self.next = next;
            if u32::from(u16::from_le_bytes(read(memory, self.avail)?)) & VRING_AVAIL_F_NO_INTERRUPT
                == 0
            {
                *interrupt |= VIRTIO_MMIO_INT_VRING;
            }
        }
        Ok(())
    }
}

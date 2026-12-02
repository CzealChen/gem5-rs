use std::collections::VecDeque;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Load {
    Read,
    Forward(Vec<u8>),
    Wait,
}

#[derive(Default)]
pub(super) struct Stores {
    entries: VecDeque<(u64, Vec<u8>)>,
    pub inflight: Option<u64>,
}

impl Stores {
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn front(&self) -> Option<&(u64, Vec<u8>)> {
        self.entries.front()
    }
    pub fn push(&mut self, address: u64, data: Vec<u8>) {
        self.entries.push_back((address, data));
    }
    pub fn acknowledge(&mut self) {
        self.entries.pop_front();
        self.inflight = None;
    }
    pub fn byte(&self, address: u64) -> Option<u8> {
        self.entries.iter().rev().find_map(|(base, data)| {
            data.get(usize::try_from(address.checked_sub(*base)?).ok()?)
                .copied()
        })
    }
    pub fn load(&self, address: u64, size: usize) -> Load {
        let bytes: Vec<_> = (0..size)
            .filter_map(|offset| self.byte(address + offset as u64))
            .collect();
        if bytes.is_empty() {
            Load::Read
        } else if bytes.len() == size {
            Load::Forward(bytes)
        } else {
            Load::Wait
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youngest_bytes_forward_and_partial_overlap_waits_for_ack() {
        let mut stores = Stores::default();
        stores.push(8, vec![1, 2, 3, 4]);
        stores.push(10, vec![9, 8]);
        assert_eq!(stores.load(8, 4), Load::Forward(vec![1, 2, 9, 8]));
        assert_eq!(stores.load(8, 8), Load::Wait);
        assert_eq!(stores.load(32, 8), Load::Read);
        assert_eq!(stores.byte(10), Some(9));
    }
}

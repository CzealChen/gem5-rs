use std::collections::VecDeque;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Load {
    Read,
    Forward(Vec<u8>),
    Wait,
}

#[derive(Clone)]
pub(super) struct Store {
    pub address: u64,
    pub data: Vec<u8>,
    retired_at: u64,
}

#[derive(Default)]
pub(super) struct Stores {
    entries: VecDeque<Store>,
    pub inflight: Option<u64>,
}

impl Stores {
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn front(&self) -> Option<&Store> {
        self.entries.front()
    }
    pub fn push(&mut self, at: u64, address: u64, data: Vec<u8>) {
        self.entries.push_back(Store {
            address,
            data,
            retired_at: at,
        });
    }
    pub fn acknowledge(&mut self, at: u64) -> u64 {
        let store = self.entries.pop_front().expect("acknowledged store");
        self.inflight = None;
        at - store.retired_at
    }
    pub fn byte(&self, address: u64, pending: Option<(u64, &[u8])>) -> Option<u8> {
        pending
            .into_iter()
            .chain(
                self.entries
                    .iter()
                    .rev()
                    .map(|store| (store.address, store.data.as_slice())),
            )
            .find_map(|(start, data)| {
                data.get(usize::try_from(address.checked_sub(start)?).ok()?)
                    .copied()
            })
    }
    pub fn load(&self, address: u64, size: usize, pending: Option<(u64, &[u8])>) -> Load {
        let bytes: Vec<_> = (0..size)
            .filter_map(|offset| self.byte(address + offset as u64, pending))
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
        stores.push(0, 8, vec![1, 2, 3, 4]);
        stores.push(0, 10, vec![9, 8]);
        assert_eq!(stores.load(8, 4, None), Load::Forward(vec![1, 2, 9, 8]));
        assert_eq!(stores.load(8, 8, None), Load::Wait);
        assert_eq!(stores.load(32, 8, None), Load::Read);
        assert_eq!(stores.byte(10, None), Some(9));
    }
}

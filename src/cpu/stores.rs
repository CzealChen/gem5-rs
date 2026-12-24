use std::collections::VecDeque;

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Load {
    Read,
    Forward { data: Vec<u8>, pending: bool },
    Wait,
}

#[derive(Clone)]
pub(crate) struct Store {
    pub address: u64,
    pub data: Vec<u8>,
    retired_at: u64,
    request: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Stores {
    entries: VecDeque<Store>,
    issued: usize,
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
            request: None,
        });
    }

    pub fn inflight(&self) -> Option<u64> {
        self.front()?.request
    }

    pub fn outstanding(&self) -> usize {
        self.entries.len() - self.issued
            + self
                .entries
                .iter()
                .take(self.issued)
                .filter(|s| s.request.is_some())
                .count()
    }

    pub fn address_for(&self, id: u64) -> Option<u64> {
        self.entries
            .iter()
            .take(self.issued)
            .find(|s| s.request == Some(id))
            .map(|s| s.address)
    }

    pub fn next_retired_at(&self) -> Option<u64> {
        Some(self.entries.get(self.issued)?.retired_at)
    }

    pub fn issue(&mut self, id: u64) -> Option<(u64, Vec<u8>)> {
        let next = self.entries.get(self.issued)?;
        if self.entries.iter().take(self.issued).any(|older| {
            older.request.is_some()
                && u128::from(older.address) < u128::from(next.address) + next.data.len() as u128
                && u128::from(next.address) < u128::from(older.address) + older.data.len() as u128
        }) {
            return None;
        }
        let store = &mut self.entries[self.issued];
        store.request = Some(id);
        self.issued += 1;
        Some((store.address, store.data.clone()))
    }

    pub fn acknowledge(&mut self, id: u64, at: u64) -> u64 {
        let store = self
            .entries
            .iter_mut()
            .take(self.issued)
            .find(|s| s.request == Some(id))
            .expect("outstanding store");
        store.request = None;
        let elapsed = at - store.retired_at;
        while self.issued != 0 && self.inflight().is_none() {
            self.entries.pop_front();
            self.issued -= 1;
        }
        elapsed
    }
    fn visible(&self) -> impl Iterator<Item = &Store> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, store)| {
                (index >= self.issued || store.request.is_some()).then_some(store)
            })
    }

    pub fn byte(&self, address: u64, pending: Option<(u64, &[u8])>) -> Option<u8> {
        pending
            .into_iter()
            .chain(
                self.visible()
                    .map(|store| (store.address, store.data.as_slice())),
            )
            .find_map(|(start, data)| {
                data.get(usize::try_from(address.checked_sub(start)?).ok()?)
                    .copied()
            })
    }
    pub fn load<'a>(
        &'a self,
        address: u64,
        size: usize,
        pending: impl IntoIterator<Item = (u64, &'a [u8])>,
    ) -> Load {
        let start = u128::from(address);
        let end = start + size as u128;
        for (store_address, data, pending) in pending.into_iter().map(|(a, d)| (a, d, true)).chain(
            self.visible()
                .map(|store| (store.address, store.data.as_slice(), false)),
        ) {
            let store_start = u128::from(store_address);
            let store_end = store_start + data.len() as u128;
            if start < store_end && store_start < end {
                if store_start <= start && end <= store_end {
                    let offset = (start - store_start) as usize;
                    return Load::Forward {
                        data: data[offset..offset + size].to_vec(),
                        pending,
                    };
                }
                return Load::Wait;
            }
        }
        Load::Read
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acknowledged_store_retains_capacity_without_shadowing_memory() {
        let mut stores = Stores::default();
        stores.push(0, 0x300, vec![1; 8]);
        stores.push(1, 0x340, vec![2; 4]);
        stores.issue(10).unwrap();
        stores.issue(11).unwrap();
        assert_eq!(stores.acknowledge(11, 4), 3);
        assert_eq!((stores.len(), stores.outstanding()), (2, 1));
        assert_eq!(stores.byte(0x340, None), None);
        assert_eq!(stores.load(0x340, 4, None), Load::Read);
        assert_eq!(stores.load(0x340, 8, None), Load::Read);
        assert_eq!(stores.byte(0x300, None), Some(1));
        stores.push(5, 0x340, vec![3; 4]);
        assert_eq!(stores.byte(0x340, None), Some(3));
        assert_eq!(stores.acknowledge(10, 6), 6);
        assert_eq!((stores.len(), stores.outstanding()), (1, 1));
    }

    #[test]
    fn youngest_partial_store_blocks_older_full_coverage() {
        let mut stores = Stores::default();
        stores.push(0, 8, vec![1, 2, 3, 4]);
        stores.push(0, 10, vec![9, 8]);
        assert_eq!(stores.load(8, 4, None), Load::Wait);
        assert_eq!(stores.load(8, 8, None), Load::Wait);
        assert_eq!(stores.load(32, 8, None), Load::Read);
        assert_eq!(stores.byte(10, None), Some(9));
    }

    #[test]
    fn separate_stores_cannot_merge_into_a_forwarded_load() {
        let mut stores = Stores::default();
        stores.push(0, 8, vec![1, 2]);
        stores.push(0, 10, vec![3, 4]);
        assert_eq!(stores.load(8, 4, None), Load::Wait);
        assert_eq!(stores.load(8, 4, Some((9, &[5, 6][..]))), Load::Wait);
    }

    #[test]
    fn youngest_complete_store_wins_over_older_partial_stores() {
        let mut stores = Stores::default();
        stores.push(0, 9, vec![1, 2]);
        stores.push(0, 8, vec![3, 4, 5, 6]);
        assert_eq!(
            stores.load(9, 2, None),
            Load::Forward {
                data: vec![4, 5],
                pending: false
            }
        );
        assert_eq!(stores.load(8, 4, Some((9, &[7][..]))), Load::Wait);
        assert_eq!(
            stores.load(8, 4, Some((0, &[7][..]))),
            Load::Forward {
                data: vec![3, 4, 5, 6],
                pending: false
            }
        );
    }
}

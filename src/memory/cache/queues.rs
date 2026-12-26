use super::{Demand, Line, ResponseResult, TransferError};
use std::collections::{BTreeMap, btree_map::Entry};

pub(super) struct Miss {
    pub(super) base: u64,
    pub(super) way: usize,
    pub(super) demands: Vec<(usize, Demand)>,
}

pub(super) struct Mshrs {
    entries: BTreeMap<usize, Miss>,
    limit: usize,
    target_limit: usize,
}

impl Mshrs {
    pub(super) fn new(limit: usize, target_limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            limit,
            target_limit,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn available(&self, reserved: usize) -> bool {
        self.entries.len() < self.limit.saturating_sub(reserved)
    }

    pub(super) fn contains(&self, tx: usize) -> bool {
        self.entries.contains_key(&tx)
    }

    pub(super) fn reserving(&self, way: usize) -> Option<usize> {
        self.entries
            .iter()
            .find_map(|(&tx, m)| (m.way == way).then_some(tx))
    }

    pub(super) fn leader(&self, base: u64) -> Option<usize> {
        self.entries
            .iter()
            .find_map(|(&tx, m)| (m.base == base).then_some(tx))
    }

    pub(super) fn merge(&mut self, leader: usize, tx: usize, demand: Demand) -> Result<bool, ()> {
        let targets = &mut self.entries.get_mut(&leader).unwrap().demands;
        if targets.len() >= self.target_limit {
            return Err(());
        }
        let prefetch = targets.is_empty();
        targets.push((tx, demand));
        Ok(prefetch)
    }

    pub(super) fn insert(&mut self, tx: usize, miss: Miss) {
        assert!(self.available(0));
        assert!(self.entries.insert(tx, miss).is_none());
    }

    pub(super) fn finish(
        &mut self,
        tx: usize,
        response: &ResponseResult,
        bytes: usize,
    ) -> Result<Miss, TransferError> {
        let Entry::Occupied(entry) = self.entries.entry(tx) else {
            return Err("unexpected cache downstream response".into());
        };
        match response {
            ResponseResult::Fault(_) => Ok(entry.remove()),
            ResponseResult::ReadData(data) if data.len() == bytes => Ok(entry.remove()),
            _ => Err("invalid cache fill response".into()),
        }
    }
}

pub(super) struct WriteQueue {
    entries: BTreeMap<u64, Line>,
    limit: usize,
}

impl WriteQueue {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            limit,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn available(&self) -> bool {
        self.entries.len() < self.limit
    }

    pub(super) fn get(&self, base: u64) -> Option<&Line> {
        self.entries.get(&base)
    }

    pub(super) fn push(&mut self, line: Line) {
        assert!(self.available());
        assert!(self.entries.insert(line.address, line).is_none());
    }

    pub(super) fn acknowledge(
        &mut self,
        address: u64,
        response: &ResponseResult,
    ) -> Result<(), TransferError> {
        let Entry::Occupied(entry) = self.entries.entry(address) else {
            return Err("unexpected writeback response".into());
        };
        if !matches!(response, ResponseResult::WriteAck) {
            return Err(TransferError {
                writeback_address: Some(address),
                message: format!("writeback at {address:#x} failed: {response:?}"),
            });
        }
        entry.remove();

        Ok(())
    }
}

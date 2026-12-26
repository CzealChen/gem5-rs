use super::{Operation, PhysicalAddress, ResponseResult, SourceId};
use std::{cell::RefCell, collections::BTreeMap, ops::RangeInclusive, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AtomicWidth {
    Word,
    Double,
}

impl AtomicWidth {
    pub const fn bytes(self) -> usize {
        match self {
            Self::Word => 4,
            Self::Double => 8,
        }
    }

    fn truncate(self, value: u64) -> u64 {
        match self {
            Self::Word => u64::from(value as u32),
            Self::Double => value,
        }
    }

    fn signed(self, value: u64) -> i64 {
        match self {
            Self::Word => i64::from(value as i32),
            Self::Double => value as i64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AtomicKind {
    LoadReserved,
    StoreConditional,
    Swap,
    Add,
    Xor,
    And,
    Or,
    Min,
    Max,
    MinUnsigned,
    MaxUnsigned,
}

impl AtomicKind {
    pub fn stored_value(self, width: AtomicWidth, result: u64, operand: u64) -> Option<u64> {
        let operand = width.truncate(operand);
        let old = width.truncate(result);
        let value = match self {
            Self::LoadReserved => return None,
            Self::StoreConditional if result != 0 => return None,
            Self::StoreConditional | Self::Swap => operand,
            Self::Add => old.wrapping_add(operand),
            Self::Xor => old ^ operand,
            Self::And => old & operand,
            Self::Or => old | operand,
            Self::Min => width.signed(old).min(width.signed(operand)) as u64,
            Self::Max => width.signed(old).max(width.signed(operand)) as u64,
            Self::MinUnsigned => old.min(operand),
            Self::MaxUnsigned => old.max(operand),
        };
        Some(width.truncate(value))
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct AtomicCounters {
    load_reserved: u64,
    store_conditional_success: u64,
    store_conditional_failure: u64,
    atomic_rmw: u64,
    reservation_write_invalidations: u64,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Reservations {
    by_source: BTreeMap<SourceId, RangeInclusive<u64>>,
    counters: AtomicCounters,
}

impl Reservations {
    fn clear(&mut self, source: SourceId) {
        self.by_source.remove(&source);
    }

    fn invalidate(&mut self, address: u64, size: usize) {
        let last = address + (size - 1) as u64;
        let previous = self.by_source.len();
        self.by_source
            .retain(|_, span| last < *span.start() || *span.end() < address);
        self.counters.reservation_write_invalidations += (previous - self.by_source.len()) as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_a_reservation_affects_only_its_source() {
        let domain = StorageDomain::default();
        let mut bytes = [0; 8];
        let lr = Operation::Atomic {
            kind: AtomicKind::LoadReserved,
            width: AtomicWidth::Double,
            operand: 0,
        };
        let sc = Operation::Atomic {
            kind: AtomicKind::StoreConditional,
            width: AtomicWidth::Double,
            operand: 7,
        };
        domain.access(Some(0), 0, &lr, &mut bytes);
        domain.access(Some(1), 0, &lr, &mut bytes);
        domain.clear(0);
        let (failed, _) = domain.access(Some(0), 0, &sc, &mut bytes);
        assert_eq!(
            failed,
            ResponseResult::ReadData(1u64.to_le_bytes().to_vec().into())
        );
        let (succeeded, _) = domain.access(Some(1), 0, &sc, &mut bytes);
        assert_eq!(
            succeeded,
            ResponseResult::ReadData(0u64.to_le_bytes().to_vec().into())
        );
        assert_eq!(bytes, 7u64.to_le_bytes());
    }
}

struct Invalidation {
    initiator: Option<SourceId>,
    address: PhysicalAddress,
    size: usize,
}

#[derive(Clone, Default)]
pub(super) struct StorageDomain {
    reservations: Rc<RefCell<Reservations>>,
    invalidations: Option<Rc<RefCell<Vec<Invalidation>>>>,
}

impl StorageDomain {
    pub fn monitored() -> Self {
        Self {
            invalidations: Some(Default::default()),
            ..Self::default()
        }
    }

    pub fn drain_invalidations(
        &self,
        mut snoop: impl FnMut(Option<SourceId>, PhysicalAddress, usize),
    ) {
        if let Some(queue) = &self.invalidations {
            for write in queue.borrow_mut().drain(..) {
                snoop(write.initiator, write.address, write.size);
            }
        }
    }

    pub fn save(&self) -> Reservations {
        self.reservations.borrow().clone()
    }
    pub fn restore(&self, state: Reservations) {
        self.reservations.replace(state);
    }

    pub fn counters(&self) -> AtomicCounters {
        self.reservations.borrow().counters
    }

    pub fn invalidate(&self, initiator: Option<SourceId>, address: u64, size: usize) {
        if size == 0 {
            return;
        }
        self.reservations.borrow_mut().invalidate(address, size);
        if let Some(queue) = &self.invalidations {
            queue.borrow_mut().push(Invalidation {
                initiator,
                address: PhysicalAddress(address),
                size,
            });
        }
    }

    pub fn clear(&self, source: SourceId) {
        self.reservations.borrow_mut().clear(source);
    }

    pub fn access(
        &self,
        initiator: Option<SourceId>,
        address: u64,
        operation: &Operation,
        bytes: &mut [u8],
    ) -> (ResponseResult, bool) {
        match *operation {
            Operation::Fetch { .. } | Operation::Read { .. } | Operation::PageTableRead => {
                (ResponseResult::ReadData((&*bytes).into()), false)
            }
            Operation::Write { ref data } => {
                bytes.copy_from_slice(data);
                if initiator.is_some() {
                    self.invalidate(initiator, address, bytes.len());
                }
                (ResponseResult::WriteAck, true)
            }
            Operation::CompareExchange {
                expected,
                replacement,
            } => {
                let observed = super::ReadData::from(&*bytes);
                let matched = bytes == expected.to_le_bytes();
                if matched {
                    bytes.copy_from_slice(&replacement.to_le_bytes());
                    self.invalidate(initiator, address, bytes.len());
                }
                (ResponseResult::ReadData(observed), matched)
            }
            Operation::Atomic {
                kind,
                width,
                operand,
            } => {
                let source = initiator.expect("atomic demand has an initiator");
                let mut state = self.reservations.borrow_mut();
                let last = address + (width.bytes() - 1) as u64;
                let mut old = [0; 8];
                old[..width.bytes()].copy_from_slice(bytes);
                let old = u64::from_le_bytes(old);
                let returned = match kind {
                    AtomicKind::LoadReserved => {
                        state.by_source.insert(source, address..=last);
                        state.counters.load_reserved += 1;
                        old
                    }
                    AtomicKind::StoreConditional => {
                        let success = state.by_source.remove(&source).is_some_and(|reserved| {
                            reserved.contains(&address) && reserved.contains(&last)
                        });
                        state.counters.store_conditional_success += u64::from(success);
                        state.counters.store_conditional_failure += u64::from(!success);
                        u64::from(!success)
                    }
                    _ => {
                        state.counters.atomic_rmw += 1;
                        old
                    }
                };
                drop(state);
                let written = kind.stored_value(width, returned, operand);
                if let Some(value) = written {
                    bytes.copy_from_slice(&value.to_le_bytes()[..width.bytes()]);
                    self.invalidate(initiator, address, width.bytes());
                }
                (
                    ResponseResult::ReadData((&returned.to_le_bytes()[..width.bytes()]).into()),
                    written.is_some(),
                )
            }
        }
    }
}

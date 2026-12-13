use super::{Fault, Prediction};
use std::collections::{BTreeMap, VecDeque};

pub(super) type Fetch = (u64, Prediction, Result<u32, Fault>);

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct Occupancy {
    pub requests: usize,
    pub slots: usize,
    pub stale: usize,
    pub request_full: bool,
    pub buffer_full: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Slot {
    request: Option<u64>,
    pc: u64,
    prediction: Prediction,
    word: Option<Result<u32, Fault>>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Frontend {
    slots: VecDeque<Slot>,
    pending: BTreeMap<u64, (u64, u64)>,
    generation: u64,
}

impl Frontend {
    pub fn occupancy(&self, depth: usize, slots: usize) -> Occupancy {
        Occupancy {
            requests: self.pending.len(),
            slots: self.slots.len(),
            stale: self
                .pending
                .values()
                .filter(|(_, generation)| *generation != self.generation)
                .count(),
            request_full: self.pending.len() >= depth,
            buffer_full: self.slots.len() >= slots,
        }
    }
    pub fn has_capacity(&self, depth: usize, slots: usize) -> bool {
        self.slots.len() < slots && self.pending.len() < depth
    }

    pub fn push(&mut self, id: u64, pc: u64, prediction: Prediction, fault: Option<Fault>) {
        if fault.is_none() {
            self.pending.insert(id, (pc, self.generation));
        }
        self.slots.push_back(Slot {
            request: fault.is_none().then_some(id),
            pc,
            prediction,
            word: fault.map(Err),
        });
    }

    pub fn waiting(&self) -> bool {
        !self.ready() && !self.pending.is_empty()
    }

    pub fn live(&self, id: u64) -> bool {
        self.pending
            .get(&id)
            .is_some_and(|(_, generation)| *generation == self.generation)
    }

    pub fn requests_on_path(&self) -> u64 {
        self.slots
            .iter()
            .filter(|slot| slot.request.is_some())
            .count() as u64
    }

    pub fn ready(&self) -> bool {
        self.slots.front().is_some_and(|s| s.word.is_some())
    }

    pub fn pop(&mut self) -> Option<Fetch> {
        if !self.ready() {
            return None;
        }
        let s = self.slots.pop_front()?;
        Some((s.pc, s.prediction, s.word.expect("ready fetch")))
    }

    pub fn redirect(&mut self) -> usize {
        let ready = self.slots.iter().filter(|s| s.word.is_some()).count();
        self.slots.clear();
        self.generation = self.generation.wrapping_add(1);
        ready
    }

    pub fn complete(
        &mut self,
        id: u64,
        stopped: bool,
        decode: impl FnOnce(u64) -> Result<u32, Fault>,
    ) -> Option<bool> {
        let (pc, generation) = self.pending.remove(&id)?;
        let stale = stopped || generation != self.generation;
        if !stale {
            let slot = self
                .slots
                .iter_mut()
                .find(|s| s.request == Some(id))
                .expect("live fetch");
            slot.word = Some(decode(pc));
        }
        Some(stale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_fetch_fault_cannot_claim_a_later_bus_response() {
        let mut frontend = Frontend::default();
        let prediction = Prediction {
            next: 4,
            taken: false,
            hit: false,
            ras: false,
            direction_index: None,
        };
        frontend.push(
            7,
            0,
            prediction,
            Some(Fault {
                reason: "instruction access fault".into(),
                pc: 0,
                addr: Some(0),
                architectural: None,
            }),
        );
        frontend.push(7, 4, prediction, None);
        assert_eq!(frontend.complete(7, false, |_| Ok(0x13)), Some(false));
        assert!(frontend.pop().unwrap().2.is_err());
        assert_eq!(frontend.pop().unwrap().2.unwrap(), 0x13);
    }

    #[test]
    fn redirect_keeps_request_credit_and_late_fault_out_of_new_stream() {
        let mut f = Frontend::default();
        let p = Prediction {
            next: 4,
            taken: false,
            hit: false,
            ras: false,
            direction_index: None,
        };
        f.push(1, 0, p, None);
        assert_eq!(f.redirect(), 0);
        assert!(f.has_capacity(2, 2));
        f.push(2, 32, p, None);
        assert!(!f.has_capacity(2, 2));
        assert_eq!(f.complete(2, false, |_| Ok(19)), Some(false));
        assert_eq!(f.pop().unwrap().0, 32);
        assert_eq!(f.complete(1, false, |_| unreachable!()), Some(true));
        f.push(3, 36, p, None);
        f.push(4, 40, p, None);
        f.complete(4, false, |_| Ok(19));
        assert!(f.pop().is_none());
        f.complete(3, false, |_| Ok(19));
        assert_eq!(f.pop().unwrap().0, 36);
        assert_eq!(f.pop().unwrap().0, 40);
    }
}

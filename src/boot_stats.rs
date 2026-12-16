use crate::{
    machine::{Machine, Privilege},
    memory::Layers,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::Rc,
};

#[derive(Clone, Serialize, Deserialize)]
struct Boundary {
    tick: u64,
    retired: u64,
    layers: Layers,
}

#[derive(Clone, Serialize, Deserialize)]
struct Trap {
    pc: u64,
    handler: u64,
    from: Privilege,
    to: Privilege,
    cause: u64,
    tval: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct HartState {
    pub pc: u64,
    pub registers: [u64; 32],
    pub csrs: crate::machine::Snapshot,
}

#[derive(Clone, Serialize, Deserialize)]
struct InFlight {
    source: usize,
    id: u64,
    address: u64,
    state: crate::memory::TransactionState,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BootReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stopped_hart: Option<HartState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    in_flight: Vec<InFlight>,
    milestones: BTreeMap<String, Boundary>,
    retired: BTreeMap<Privilege, u64>,
    traps: BTreeMap<Privilege, BTreeMap<u64, u64>>,
    returns: u64,
    csr: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    csr_serialization_ticks: Option<u64>,
    wfi: u64,
    recent_instructions: VecDeque<(u64, u32)>,
    recent_traps: VecDeque<Trap>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct State {
    report: BootReport,
    entries: [u64; 2],
    next: usize,
    total: u64,
    mode: Privilege,
    pending: Option<String>,
}

#[derive(Clone)]
pub struct BootStats(Rc<RefCell<State>>);

impl BootStats {
    pub(crate) fn save(&self) -> State {
        self.0.borrow().clone()
    }
    pub(crate) fn restore(&self, state: State) -> Result<(), String> {
        let initial = self.0.borrow();
        if state.entries != initial.entries
            || state.next > 4
            || state
                .report
                .retired
                .keys()
                .ne(initial.report.retired.keys())
            || state
                .report
                .retired
                .values()
                .try_fold(0u64, |total, n| total.checked_add(*n))
                != Some(state.total)
            || !state.report.in_flight.is_empty()
            || state.report.stopped_hart.is_some()
            || state.report.csr_serialization_ticks.is_some()
            || state.report.recent_instructions.len() > 16
            || state.report.recent_traps.len() > 8
            || state.report.milestones.keys().any(|name| {
                !matches!(
                    name.as_str(),
                    "firmware" | "payload" | "user" | "poweroff_request"
                )
            })
        {
            return Err("invalid boot statistics checkpoint".into());
        }
        drop(initial);
        self.0.replace(state);
        Ok(())
    }

    pub fn new(firmware: u64, payload: u64) -> Self {
        Self(Rc::new(RefCell::new(State {
            report: BootReport {
                stopped_hart: None,
                in_flight: Vec::new(),
                milestones: BTreeMap::new(),
                retired: [Privilege::Machine, Privilege::Supervisor, Privilege::User]
                    .map(|mode| (mode, 0))
                    .into(),
                traps: BTreeMap::new(),
                returns: 0,
                csr: 0,
                csr_serialization_ticks: None,
                wfi: 0,
                recent_instructions: VecDeque::with_capacity(16),
                recent_traps: VecDeque::with_capacity(8),
            },
            entries: [firmware, payload],
            next: 0,
            total: 0,
            mode: Privilege::Machine,
            pending: None,
        })))
    }

    pub fn retired(&self, pc: u64, word: u32, next_mode: Privilege) {
        let mut state = self.0.borrow_mut();
        let mode = state.mode;
        let mark = match (state.next, mode) {
            (0, Privilege::Machine) if pc == state.entries[0] => Some("firmware"),
            (1, Privilege::Supervisor) if pc == state.entries[1] => Some("payload"),
            (2, Privilege::User) => Some("user"),
            _ => None,
        };
        if let Some(name) = mark {
            state.pending = Some(name.into());
            state.next += 1;
        }
        state.mode = next_mode;
        state.total += 1;
        *state.report.retired.get_mut(&mode).unwrap() += 1;
        match word {
            0x30200073 | 0x10200073 => state.report.returns += 1,
            0x10500073 => state.report.wfi += 1,
            _ if crate::riscv::isa::is_csr(word) => state.report.csr += 1,
            _ => {}
        }
        let recent = &mut state.report.recent_instructions;
        if recent.len() == 16 {
            recent.pop_front();
        }
        recent.push_back((pc, word));
    }

    pub(crate) fn trapped(&self, pc: u64, handler: u64, machine: &Machine, regs: &[u64; 32]) {
        let mut state = self.0.borrow_mut();
        let from = state.mode;
        let to = machine.mode();
        let snapshot = machine.snapshot();
        let (cause, tval) = if to == Privilege::Supervisor {
            (snapshot.scause, snapshot.stval)
        } else {
            (snapshot.mcause, snapshot.mtval)
        };
        *state
            .report
            .traps
            .entry(from)
            .or_default()
            .entry(cause)
            .or_default() += 1;
        if state.next == 3
            && from == Privilege::User
            && cause == 8
            && regs[17] == 142
            && regs[12] == 0x4321fedc
        {
            state.pending = Some("poweroff_request".into());
            state.next += 1;
        }
        let recent = &mut state.report.recent_traps;
        if recent.len() == 8 {
            recent.pop_front();
        }
        recent.push_back(Trap {
            pc,
            handler,
            from,
            to,
            cause,
            tval,
        });
        state.mode = to;
    }

    pub(crate) fn pending(&self) -> bool {
        self.0.borrow().pending.is_some()
    }

    pub fn capture(&self, tick: u64, layers: &Layers) {
        let mut state = self.0.borrow_mut();
        if let Some(name) = state.pending.take() {
            let retired = state.total;
            state.report.milestones.insert(
                name,
                Boundary {
                    tick,
                    retired,
                    layers: layers.clone(),
                },
            );
        }
    }

    pub fn finish(&self, tick: u64, layers: &Layers) -> BootReport {
        let state = self.0.borrow();
        let mut report = state.report.clone();
        report.csr_serialization_ticks = layers.iter().find_map(|(name, counts)| {
            name.strip_prefix("cpu/")?;
            counts.get("csr_serialization_ticks").copied()
        });
        report.milestones.insert(
            "stop".into(),
            Boundary {
                tick,
                retired: state.total,
                layers: layers.clone(),
            },
        );
        report
    }

    pub(crate) fn stopped_requests<'a>(
        &self,
        requests: impl Iterator<Item = &'a crate::memory::Transaction>,
    ) {
        self.0.borrow_mut().report.in_flight = requests
            .filter(|r| r.withdrawn_at.is_none() && r.delivered_at.is_none())
            .take(16)
            .map(|r| InFlight {
                source: r.request.source,
                id: r.request.id,
                address: r.request.address.0,
                state: r.state(),
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_rejects_oversized_diagnostics_and_unknown_milestones() {
        let stats = BootStats::new(0x8000, 0xa000);
        let saved = stats.save();
        let mut instructions = saved.clone();
        instructions.report.recent_instructions =
            (0..17).map(|index| (0x8000 + index, 0x13)).collect();
        assert!(stats.restore(instructions).is_err());
        let mut traps = saved.clone();
        traps.report.recent_traps = (0..9)
            .map(|index| Trap {
                pc: index,
                handler: index,
                from: Privilege::Machine,
                to: Privilege::Supervisor,
                cause: index,
                tval: index,
            })
            .collect();
        assert!(stats.restore(traps).is_err());
        let mut milestone = saved.clone();
        milestone.report.milestones.insert(
            "stop".into(),
            Boundary {
                tick: 0,
                retired: 0,
                layers: Layers::new(),
            },
        );
        assert!(stats.restore(milestone).is_err());
        stats.restore(saved).unwrap();
    }
}

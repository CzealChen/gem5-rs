use super::*;
use crate::address::PhysicalAddress;

#[derive(Default)]
pub(super) struct PortPressure {
    pub(super) data_port: Option<crate::memory::SourceId>,
    rejected: BTreeMap<u64, crate::memory::SourceId>,
}

impl PortPressure {
    pub(super) fn reject(&mut self, request: &crate::memory::Request) {
        self.rejected.insert(request.id, request.source);
    }

    pub(super) fn release(&mut self, id: u64, iq: &mut IssueQueue) {
        if self.rejected.remove(&id).is_some() && !self.data_blocked() {
            iq.port_available();
        }
    }

    pub(super) fn data_blocked(&self) -> bool {
        self.rejected
            .values()
            .any(|&port| self.data_port.is_none_or(|data| data == port))
    }

    pub(super) fn fetch_blocked(&self) -> bool {
        self.rejected
            .values()
            .any(|&port| self.data_port != Some(port))
    }
}

enum LsqRequest {
    Walk {
        seq: u64,
        walk: Walk,
    },
    Transfer {
        seq: u64,
        admitted: bool,
        pending: Pending,
        physical: PhysicalAddress,
    },
    CancelledLoad {
        admitted: bool,
    },
    CancelledWalk(Walk),
}

impl LsqRequest {
    fn cancel_load(&mut self) -> u64 {
        let Self::Transfer {
            admitted, pending, ..
        } = self
        else {
            return 0;
        };
        assert!(matches!(pending.access(), Access::Read { .. }));
        let admitted = *admitted;
        *self = Self::CancelledLoad { admitted };
        u64::from(admitted)
    }
}

#[derive(Default)]
pub(super) struct DataRequests {
    inflight: BTreeMap<u64, LsqRequest>,
    withdrawals: Vec<(u64, u64)>,
}

impl DataRequests {
    pub(super) fn len(&self) -> usize {
        self.inflight.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.inflight.is_empty()
    }

    pub(super) fn has_transfer(&self) -> bool {
        self.inflight
            .values()
            .any(|request| matches!(request, LsqRequest::Transfer { .. }))
    }

    #[cfg(test)]
    pub(super) fn transferring(&self, target: u64) -> bool {
        self.inflight
            .values()
            .any(|request| matches!(request, LsqRequest::Transfer { seq, .. } if *seq == target))
    }

    fn send(&mut self, action: SourceAction, request: LsqRequest, actions: &mut Vec<SourceAction>) {
        let SourceAction::Send { id, .. } = action else {
            unreachable!()
        };
        assert!(self.inflight.insert(id, request).is_none());
        actions.push(action);
    }

    pub(super) fn admit_load(&mut self, id: u64) -> bool {
        match self.inflight.get_mut(&id).expect("outstanding load") {
            LsqRequest::Transfer { admitted, .. } => {
                assert!(!*admitted, "duplicate load admission");
                *admitted = true;
                true
            }
            LsqRequest::CancelledLoad { admitted } => {
                assert!(!*admitted, "duplicate cancelled load admission");
                *admitted = true;
                false
            }
            _ => unreachable!("load admission for page walk"),
        }
    }

    pub(super) fn stop(&mut self) -> u64 {
        self.inflight
            .values_mut()
            .filter_map(|request| match request {
                LsqRequest::Transfer { pending, .. }
                    if matches!(pending.access(), Access::Read { .. }) =>
                {
                    Some(request.cancel_load())
                }
                _ => None,
            })
            .sum()
    }

    pub(super) fn squash(&mut self, first: u64, due: u64) -> u64 {
        let mut loads = 0;
        for (&id, request) in &mut self.inflight {
            match request {
                LsqRequest::Transfer { seq, .. } if *seq >= first => {
                    loads += request.cancel_load();
                }
                LsqRequest::Walk { seq, .. } if *seq >= first => {
                    let LsqRequest::Walk { walk, .. } =
                        std::mem::replace(request, LsqRequest::CancelledLoad { admitted: false })
                    else {
                        unreachable!()
                    };
                    *request = LsqRequest::CancelledWalk(walk);
                }
                _ => continue,
            }
            self.withdrawals.push((id, due));
        }
        loads
    }

    pub(super) fn drain_withdrawals(&mut self, emit: &mut dyn FnMut(u64, crate::clock::Tick)) {
        for (id, due) in self.withdrawals.drain(..) {
            emit(id, crate::clock::Tick(due));
        }
    }

    fn take(&mut self, id: u64) -> Option<LsqRequest> {
        let request = self.inflight.remove(&id)?;
        self.withdrawals.retain(|&(pending, _)| pending != id);
        Some(request)
    }

    pub(super) fn withdraw(&mut self, id: u64) -> Option<Walk> {
        match self.take(id)? {
            LsqRequest::Walk { walk, .. } => Some(walk),
            LsqRequest::CancelledWalk(walk) => Some(walk),
            LsqRequest::CancelledLoad { .. } => None,
            LsqRequest::Transfer { .. } => None,
        }
    }
}

impl OutOfOrderCore {
    pub(super) fn send_memory(
        &mut self,
        at: u64,
        seq: u64,
        pending: Pending,
        physical: PhysicalAddress,
        actions: &mut Vec<SourceAction>,
    ) {
        let action = self.requests.send_data(at, physical, &pending);
        self.data_requests.send(
            action,
            LsqRequest::Transfer {
                seq,
                admitted: false,
                pending,
                physical,
            },
            actions,
        );
    }

    pub(super) fn send_walk(
        &mut self,
        at: u64,
        seq: u64,
        walk: Walk,
        address: PhysicalAddress,
        operation: Operation,
        actions: &mut Vec<SourceAction>,
    ) {
        self.lsq.set_walking(seq, true);
        let action = self.requests.send(at, address, operation);
        self.data_requests
            .send(action, LsqRequest::Walk { seq, walk }, actions);
    }

    pub(super) fn data_response(
        &mut self,
        at: u64,
        r: crate::memory::Response,
        actions: &mut Vec<SourceAction>,
    ) {
        match self
            .data_requests
            .take(r.id)
            .expect("outstanding data request")
        {
            LsqRequest::CancelledLoad { .. } => {}
            LsqRequest::CancelledWalk(walk) => {
                self.arch
                    .machine
                    .as_mut()
                    .unwrap()
                    .cancel_walk(walk, Some(&r.result), at);
            }
            LsqRequest::Walk { seq, walk } => {
                if self.lifecycle.stopped() {
                    self.arch
                        .machine
                        .as_mut()
                        .unwrap()
                        .cancel_walk(walk, Some(&r.result), at);
                    return;
                }
                if let Some(address) = walk.updated_pte(&r.result)
                    && let Some(reader) = self.lsq.younger_pte_reader(seq, address)
                {
                    let before = self.stage_usage();
                    self.replay_load(reader, at, None);
                    self.report_releases(at, before);
                }
                let translation = self
                    .arch
                    .machine
                    .as_mut()
                    .unwrap()
                    .resume_walk(walk, &r.result, at);
                match translation {
                    Translation::Walk(next, _, Operation::CompareExchange { .. })
                        if self.rob.head(at) != Some(seq) || self.stores.len() != 0 =>
                    {
                        self.arch
                            .machine
                            .as_mut()
                            .unwrap()
                            .cancel_walk(next, None, at);
                        self.lsq.set_walking(seq, false);
                        self.rob.get_mut(&seq).unwrap().gate = CommitGate::AwaitCommit(at);
                    }
                    Translation::Walk(next, address, operation) => {
                        self.send_walk(at, seq, next, address, operation, actions);
                    }
                    Translation::Physical(physical) => {
                        self.lsq.set_translation(seq, Some(Ok(physical)));
                    }
                    Translation::Fault(fault) => {
                        self.lsq.set_translation(seq, Some(Err(fault)));
                    }
                    Translation::Busy | Translation::Stale => {
                        self.lsq.set_walking(seq, false);
                    }
                }
                if self.lsq.can_retry(seq) {
                    self.iq.resume_memory(seq);
                }
            }
            LsqRequest::Transfer {
                seq,
                pending,
                physical,
                ..
            } => {
                if self.lsq.release_atomic_store(seq) {
                    self.report_store_release(at, 1);
                }
                if matches!(pending.access(), Access::Read { .. }) {
                    self.metrics.loads_completed += 1;
                }
                let (response, target) = riscv::Response::from_memory(&r.result);
                let effect = self.arch.memory_effect(&pending, physical, &r.result);
                let exit = self.exit.take();
                let pc = pending.pc();
                let (commit, fault) = match pending.complete(response) {
                    Ok(commit) => (commit, None),
                    Err(fault) => (
                        riscv::Commit {
                            pc,
                            instruction: 0,
                            next_pc: pc,
                            register_write: None,
                        },
                        Some(isa_fault(fault, target)),
                    ),
                };
                self.schedule_writeback(
                    at,
                    seq,
                    PendingWriteback {
                        commit,
                        fault,
                        effect,
                        exit_code: exit,
                    },
                    0,
                );
            }
        }
    }
}

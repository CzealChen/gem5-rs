use super::{RamulatorAccessKind, RamulatorBackend, RamulatorPreset, RamulatorToken, SendOutcome};
use crate::address::PhysicalAddress;
use crate::memory::{
    Counters, Fault, MemoryTarget, Request, ResponseResult, StorageDomain, TargetCompletion,
    TargetContext, TargetRequestId, TargetSend, counters, store::RamStore,
};
use foldhash::HashMap;
use std::ops::Range;

struct BurstTail {
    parent: TargetRequestId,
    bytes: Range<usize>,
    kind: RamulatorAccessKind,
    ingress: i32,
}

struct Parent {
    remaining: usize,
    response: ResponseResult,
}

#[derive(Default, serde::Serialize)]
struct DramCounters {
    read_bursts: u64,
    write_bursts: u64,
    rejected_bursts: u64,
    completed_bursts: u64,
    synchronous_completions: u64,
}

pub(in crate::memory) struct RamulatorTarget {
    backend: RamulatorBackend,
    storage: RamStore,
    burst_bytes: usize,
    write_bus_cycles: u64,
    write_bus_until: u64,
    parents: HashMap<TargetRequestId, Parent>,
    bursts: HashMap<RamulatorToken, TargetRequestId>,
    tail: Option<BurstTail>,
    next_token: u64,
    retry_armed: bool,
    stats: DramCounters,
}

impl RamulatorTarget {
    pub(in crate::memory) fn new(
        preset: RamulatorPreset,
        ticks_per_second: u64,
        size_bytes: usize,
        domain: StorageDomain,
    ) -> Result<Self, String> {
        let backend = preset.instantiate(ticks_per_second, size_bytes)?;
        let write_bus_cycles = backend.write_bus_cycles();
        if write_bus_cycles == 0 {
            return Err("Ramulator DDR4 preset requires positive write bus timing".into());
        }
        Ok(Self {
            burst_bytes: backend.tx_bytes() as usize,
            backend,
            storage: RamStore::new(size_bytes, domain)?,
            write_bus_cycles,
            write_bus_until: 0,
            parents: HashMap::default(),
            bursts: HashMap::default(),
            tail: None,
            next_token: 0,
            retry_armed: false,
            stats: DramCounters::default(),
        })
    }

    fn send_burst(&mut self, tail: &mut BurstTail) -> Result<bool, String> {
        let offset = tail.bytes.start;
        let size = tail
            .bytes
            .len()
            .min(self.burst_bytes - offset % self.burst_bytes);
        let token = RamulatorToken(self.next_token);
        let next_token = self
            .next_token
            .checked_add(1)
            .ok_or("DRAM burst token exhausted")?;
        let result = self
            .backend
            .try_send(
                token,
                tail.kind,
                PhysicalAddress(offset as u64),
                size,
                tail.ingress,
            )
            .map_err(|err| err.to_string())?;
        if result == SendOutcome::Rejected {
            self.stats.rejected_bursts += 1;
            return Ok(false);
        }
        self.next_token = next_token;
        tail.bytes.start += size;
        self.bursts.insert(token, tail.parent);
        match tail.kind {
            RamulatorAccessKind::Read => self.stats.read_bursts += 1,
            RamulatorAccessKind::Write => self.stats.write_bursts += 1,
        }
        Ok(true)
    }

    fn deliver_callbacks(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        for callback in self
            .backend
            .drain_completions()
            .map_err(|err| err.to_string())?
        {
            let id = self
                .bursts
                .remove(&callback.token)
                .ok_or("unmatched DRAM burst")?;
            self.stats.completed_bursts += 1;
            self.stats.synchronous_completions += u64::from(callback.synchronous);
            if callback.kind == RamulatorAccessKind::Write && !callback.synchronous {
                let end = self
                    .backend
                    .cycle()
                    .checked_add(self.write_bus_cycles)
                    .ok_or("DRAM write bus cycle overflow")?;
                self.write_bus_until = self.write_bus_until.max(end);
            }
            let parent = self
                .parents
                .get_mut(&id)
                .ok_or("unmatched DRAM parent request")?;
            parent.remaining -= 1;
            if parent.remaining == 0 {
                let parent = self.parents.remove(&id).unwrap();
                ctx.complete(id, TargetCompletion::Respond(parent.response));
            }
        }
        Ok(())
    }

    fn send_tail(&mut self, mut tail: BurstTail) -> Result<(), String> {
        while !tail.bytes.is_empty() {
            if !self.send_burst(&mut tail)? {
                self.tail = Some(tail);
                break;
            }
        }
        Ok(())
    }
}

impl MemoryTarget for RamulatorTarget {
    fn start(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        ctx.wake_at(self.backend.clock().cycle_ticks());
        Ok(())
    }

    fn ram_slice(&self, offset: usize, len: usize) -> Option<&[u8]> {
        self.storage.slice(offset, len)
    }

    fn validate(&self, _offset: usize, request: &Request) -> Result<(), Fault> {
        if request
            .address
            .0
            .is_multiple_of(request.operation.size() as u64)
        {
            Ok(())
        } else {
            Err(Fault::Misaligned)
        }
    }

    fn try_send(
        &mut self,
        id: TargetRequestId,
        offset: usize,
        request: &Request,
        ctx: &mut TargetContext,
    ) -> Result<TargetSend, String> {
        if let Err(fault) = self.validate(offset, request) {
            return Ok(TargetSend::Fault(fault));
        }
        let clock = self.backend.clock();
        clock
            .tick_for_cycle(self.backend.cycle())
            .and_then(|edge| clock.next_tick(edge))
            .map_err(|err| err.to_string())?;
        let end = offset + request.operation.size();
        let kind = if request.operation.carries_write_data() {
            RamulatorAccessKind::Write
        } else {
            RamulatorAccessKind::Read
        };
        let mut tail = BurstTail {
            parent: id,
            bytes: offset..end,
            kind,
            ingress: i32::try_from(request.source).map_err(|_| "DRAM ingress ID overflow")?,
        };
        if self.tail.is_some() || !self.send_burst(&mut tail)? {
            self.retry_armed = true;
            return Ok(TargetSend::Rejected);
        }
        self.parents.insert(
            id,
            Parent {
                remaining: (end - 1) / self.burst_bytes - offset / self.burst_bytes + 1,
                response: self.storage.apply(offset, request)?,
            },
        );
        self.send_tail(tail)?;
        self.deliver_callbacks(ctx)?;
        Ok(TargetSend::Accepted)
    }

    fn advance(&mut self, ctx: &mut TargetContext) -> Result<(), String> {
        let now = self.backend.tick().map_err(|err| err.to_string())?;
        if now != ctx.now() {
            return Err("Ramulator wake does not match the DRAM clock edge".into());
        }
        self.deliver_callbacks(ctx)?;
        if let Some(tail) = self.tail.take() {
            self.send_tail(tail)?;
            self.deliver_callbacks(ctx)?;
        }
        if self.tail.is_none() && std::mem::take(&mut self.retry_armed) {
            ctx.notify_retry();
        }
        match self.backend.clock().next_tick(now) {
            Ok(next) => ctx.wake_at(next),
            Err(err) if self.pending_work() != 0 || self.retry_armed => return Err(err.to_string()),
            Err(_) => {}
        }
        Ok(())
    }

    fn pending_work(&self) -> usize {
        self.parents.len() + usize::from(self.backend.cycle() < self.write_bus_until)
    }

    fn dram_counters(&self) -> Option<Counters> {
        let mut counts = counters(&self.stats);
        counts.insert("cycles".into(), self.backend.cycle());
        Some(counts)
    }

    fn initialize(&mut self, offset: usize, data: &[u8]) -> Result<(), String> {
        self.storage.initialize(offset, data)
    }
}

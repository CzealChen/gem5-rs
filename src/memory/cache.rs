pub mod arrays;

use super::{Fault, Operation, ResponseResult};
use foldhash::HashMap;
mod policy;
mod queues;
pub use policy::{Prefetcher, Replacement};
use queues::{Miss, Mshrs, WriteQueue};

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub read_only: bool,
    pub start: u64,
    pub size_bytes: u64,
    pub line_bytes: usize,
    pub sets: usize,
    #[serde(default = "one")]
    pub ways: usize,
    #[serde(default, skip_serializing_if = "Replacement::is_lru")]
    pub replacement: Replacement,
    #[serde(default = "one")]
    pub demand_slots: usize,
    #[serde(default = "one")]
    pub mshrs: usize,
    #[serde(default = "one")]
    pub targets_per_mshr: usize,
    #[serde(default = "one")]
    pub writeback_slots: usize,
    #[serde(
        default,
        rename = "next_line_prefetch",
        alias = "prefetcher",
        deserialize_with = "Prefetcher::decode",
        serialize_with = "Prefetcher::encode"
    )]
    pub prefetcher: Prefetcher,

    #[serde(default)]
    pub tag_ports: Option<arrays::ArrayPorts>,
    #[serde(default)]
    pub data_ports: Option<arrays::ArrayPorts>,
    #[serde(default)]
    pub data_latency: u64,
    pub lookup_latency: u64,
    pub response_latency: u64,
    pub bypass_latency: u64,
    pub install_latency: u64,
    pub observe: Vec<u64>,
}

impl Config {
    pub(super) fn coverage(&self) -> std::ops::Range<u64> {
        self.start..self.start + self.size_bytes
    }

    pub(crate) fn background_window(&self) -> Result<std::num::NonZeroUsize, String> {
        self.writeback_slots
            .checked_add(usize::from(self.prefetcher != Prefetcher::Disabled))
            .and_then(std::num::NonZeroUsize::new)
            .ok_or_else(|| "invalid cache request window".into())
    }

    pub(crate) fn output_limit(&self, upstream: usize) -> Result<usize, String> {
        self.demand_slots
            .min(upstream)
            .checked_add(self.background_window()?.get())
            .ok_or_else(|| "cache request window overflow".into())
    }

    pub(crate) fn capacity_bytes(&self) -> Result<usize, String> {
        self.line_bytes
            .checked_mul(self.sets)
            .and_then(|n| n.checked_mul(self.ways))
            .ok_or_else(|| "cache capacity exceeds addressable size".into())
    }

    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.size_bytes == 0
            || self.start.checked_add(self.size_bytes).is_none()
            || !self.line_bytes.is_power_of_two()
            || !self.sets.is_power_of_two()
            || self.ways == 0
            || self.lookup_latency == 0
            || !self.start.is_multiple_of(self.line_bytes as u64)
            || !self.size_bytes.is_multiple_of(self.line_bytes as u64)
        {
            return Err(
                "invalid cache geometry, coverage range, line alignment or lookup latency".into(),
            );
        }
        if [
            self.demand_slots,
            self.mshrs,
            self.targets_per_mshr,
            self.writeback_slots,
        ]
        .contains(&0)
        {
            return Err("cache resource counts must be positive".into());
        }
        self.capacity_bytes()?;
        Ok(())
    }
}

#[cfg(feature = "python")]
pub(crate) fn next_line_prefetch() -> bool {
    Prefetcher::default() == Prefetcher::NextLine
}

fn one() -> usize {
    1
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Line {
    address: u64,
    data: Vec<u8>,
    dirty: bool,
    prefetched: bool,
    #[serde(rename = "last_used")]
    replacement_rank: u64,
}

struct Demand {
    initiator: Option<super::SourceId>,
    address: u64,
    operation: Operation,
    miss: bool,
}

struct Victim {
    way: usize,
    dirty: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stall {
    Mshr,
    Fill(usize),
    Bypass,
    Drain,
    Writeback(u64),
    Replacement(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Access,
    Blocked,
    Merged(usize),
    Send(u64, Operation),
    Replace {
        fill: u64,
        victim: u64,
        data: Vec<u8>,
    },
    Respond(ResponseResult),
    HitRespond(ResponseResult),
}

#[derive(Clone, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CacheStats {
    pub tag_accesses: u64,
    pub data_accesses: u64,
    pub tag_wait_ticks: u64,
    pub data_wait_ticks: u64,
    pub responses: u64,
    pub retries: u64,
    pub accepted: u64,
    pub rejected: u64,
    pub occupied_ticks: u64,
    pub prefetches: u64,
    pub prefetch_hits: u64,
    pub prefetch_merges: u64,
    pub prefetch_unused: u64,
    pub hits: u64,
    pub misses: u64,
    pub merged: u64,
    pub mshr_full: u64,
    pub target_list_full: u64,
    pub reserved_way_stalls: u64,
    pub writeback_full: u64,
    pub writeback_conflicts: u64,

    pub bypasses: u64,
    pub write_allocations: u64,
    pub writebacks: u64,
    pub fill_bytes: u64,
    pub writeback_bytes: u64,
}

#[derive(Debug, snafu::Snafu)]
#[snafu(display("{message}"))]
pub struct TransferError {
    pub writeback_address: Option<u64>,
    pub message: String,
}

impl From<&str> for TransferError {
    fn from(message: &str) -> Self {
        Self {
            writeback_address: None,
            message: message.into(),
        }
    }
}

#[derive(Default)]
pub(super) struct DirtyScan {
    sequence: u64,
    next: usize,
}

pub struct Cache {
    domain: super::StorageDomain,
    lines: Vec<Option<Line>>,
    bytes: usize,
    read_only: bool,
    ways: usize,
    replacement: Replacement,
    accesses: HashMap<usize, (usize, Demand)>,
    misses: Mshrs,
    writebacks: WriteQueue,
    pub(super) bypass: Option<usize>,
    sequence: u64,
    pub stats: CacheStats,
}

pub type L1 = Cache;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CacheState {
    lines: Vec<Option<Line>>,
    sequence: u64,
    stats: CacheStats,
}

impl Cache {
    pub(super) fn save(&self) -> Result<CacheState, String> {
        if !self.accesses.is_empty()
            || !self.misses.is_empty()
            || !self.writebacks.is_empty()
            || self.bypass.is_some()
        {
            return Err("outstanding cache access prevents checkpoint".into());
        }
        Ok(CacheState {
            lines: self.lines.clone(),
            sequence: self.sequence,
            stats: self.stats.clone(),
        })
    }

    pub(super) fn restore(
        &mut self,
        state: CacheState,
        range: std::ops::Range<u64>,
    ) -> Result<(), String> {
        if state.lines.len() != self.lines.len() {
            return Err("checkpoint cache geometry mismatch".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for (index, slot) in state.lines.iter().enumerate() {
            let Some(line) = slot else { continue };
            if !range.contains(&line.address)
                || !line.address.is_multiple_of(self.bytes as u64)
                || line.data.len() != self.bytes
                || !self.set(line.address).contains(&index)
                || (self.read_only && line.dirty)
                || line.replacement_rank > state.sequence
                || !seen.insert(line.address)
            {
                return Err("invalid cache line in checkpoint".into());
            }
        }
        self.lines = state.lines;
        self.sequence = state.sequence;
        self.stats = state.stats;
        Ok(())
    }

    pub(super) fn next_dirty(&self, scan: &mut DirtyScan) -> Option<(u64, Vec<u8>)> {
        if scan.sequence != self.sequence {
            scan.sequence = self.sequence;
            scan.next = 0;
        }
        while let Some(slot) = self.lines.get(scan.next) {
            scan.next += 1;
            if let Some(line) = slot
                && line.dirty
            {
                return Some((line.address, line.data.clone()));
            }
        }
        None
    }

    pub(super) fn acknowledge_sync_write(&mut self, scan: &DirtyScan, request: &super::Request) {
        let Operation::Write { data } = &request.operation else {
            unreachable!("instruction writeback must carry data")
        };
        if let Some(line) = &mut self.lines[scan.next - 1]
            && line.address == request.address.0
            && line.data == *data
        {
            line.dirty = false;
        }
        self.stats.writebacks += 1;
        self.stats.writeback_bytes += self.bytes as u64;
    }

    fn remove_line(&mut self, way: usize) -> Option<Line> {
        let line = self.lines[way].take()?;
        self.stats.prefetch_unused += u64::from(line.prefetched);
        Some(line)
    }

    pub(crate) fn invalidate_clean(&mut self) {
        assert!(
            self.accesses.is_empty()
                && self.misses.is_empty()
                && self.writebacks.is_empty()
                && self.bypass.is_none()
        );
        assert!(self.lines.iter().flatten().all(|line| !line.dirty));
        for way in 0..self.lines.len() {
            self.remove_line(way);
        }
    }

    pub fn new(bytes: usize, sets: usize, read_only: bool) -> Result<Self, String> {
        Self::with_ways(bytes, sets, 1, read_only, super::StorageDomain::default())
    }

    fn with_ways(
        bytes: usize,
        sets: usize,
        ways: usize,
        read_only: bool,
        domain: super::StorageDomain,
    ) -> Result<Self, String> {
        if !bytes.is_power_of_two() || !sets.is_power_of_two() || ways == 0 {
            return Err("invalid cache geometry".into());
        }
        let count = sets.checked_mul(ways).ok_or("cache geometry overflow")?;
        let mut lines = Vec::new();
        lines.try_reserve_exact(count).map_err(|e| e.to_string())?;
        lines.resize_with(count, || None);
        Ok(Self {
            domain,
            lines,
            bytes,
            ways,
            replacement: Replacement::default(),
            read_only,
            accesses: HashMap::default(),
            misses: Mshrs::new(1, 1),
            writebacks: WriteQueue::new(1),
            bypass: None,
            sequence: 0,
            stats: CacheStats::default(),
        })
    }

    pub(super) fn configured(
        config: &Config,
        domain: super::StorageDomain,
    ) -> Result<Self, String> {
        config.validate()?;
        let mut model = Self::with_ways(
            config.line_bytes,
            config.sets,
            config.ways,
            config.read_only,
            domain,
        )?;
        model.replacement = config.replacement;
        model.misses = Mshrs::new(config.mshrs, config.targets_per_mshr);
        model.writebacks = WriteQueue::new(config.writeback_slots);
        Ok(model)
    }

    fn set(&self, address: u64) -> std::ops::Range<usize> {
        let set = (address / self.bytes as u64) as usize & (self.lines.len() / self.ways - 1);
        set * self.ways..(set + 1) * self.ways
    }

    fn victim(&self, address: u64) -> Option<Victim> {
        self.set(address)
            .filter(|&w| {
                self.misses.reserving(w).is_none()
                    && !self.accesses.values().any(|(way, _)| *way == w)
            })
            .min_by_key(|&w| self.lines[w].as_ref().map(|l| l.replacement_rank))
            .map(|way| Victim {
                way,
                dirty: self.lines[way].as_ref().is_some_and(|line| line.dirty),
            })
    }

    fn can_evict(&self, dirty: bool) -> bool {
        !dirty || self.writebacks.available()
    }

    pub(super) fn reserve_prefetch(&mut self, tx: usize, base: u64) -> bool {
        if !self.ready(&Stall::Bypass)
            || !self.misses.available(1)
            || self.resident_way(base).is_some()
            || self.misses.leader(base).is_some()
            || !self.ready(&Stall::Writeback(base))
        {
            return false;
        }
        let Some(Victim { way, dirty: false }) = self.victim(base) else {
            return false;
        };
        self.misses.insert(
            tx,
            Miss {
                base,
                way,
                demands: Vec::new(),
            },
        );
        self.stats.prefetches += 1;
        true
    }

    fn resident_way(&self, base: u64) -> Option<usize> {
        self.set(base).find(|&way| {
            self.lines[way]
                .as_ref()
                .is_some_and(|line| line.address == base)
        })
    }

    fn segments(
        line_bytes: usize,
        address: u64,
        size: usize,
    ) -> impl Iterator<Item = (u64, std::ops::Range<usize>, std::ops::Range<usize>)> {
        let mut cursor = 0;
        std::iter::from_fn(move || {
            if cursor == size {
                return None;
            }
            let current = address + cursor as u64;
            let offset = current as usize & (line_bytes - 1);
            let len = (size - cursor).min(line_bytes - offset);
            let start = cursor;
            cursor += len;
            Some((current - offset as u64, offset..offset + len, start..cursor))
        })
    }

    pub(super) fn overlay(&self, address: u64, bytes: &mut [u8]) {
        for (base, line, part) in Self::segments(self.bytes, address, bytes.len()) {
            if let Some(way) = self.resident_way(base) {
                bytes[part].copy_from_slice(&self.lines[way].as_ref().unwrap().data[line]);
            }
        }
    }

    pub(super) fn patch_resident(&mut self, address: u64, bytes: &[u8]) {
        for (base, line, part) in Self::segments(self.bytes, address, bytes.len()) {
            if let Some(way) = self.resident_way(base) {
                self.lines[way].as_mut().unwrap().data[line].copy_from_slice(&bytes[part]);
            }
        }
    }

    pub fn observe(&self, address: u64) -> Option<u8> {
        let offset = address as usize & (self.bytes - 1);
        self.lines[self.set(address)]
            .iter()
            .flatten()
            .find(|line| line.address == address - offset as u64)
            .or_else(|| self.writebacks.get(address - offset as u64))
            .map(|line| line.data[offset])
    }

    pub fn lookup(
        &mut self,
        address: u64,
        operation: Operation,
        cacheable: bool,
    ) -> Result<Action, String> {
        if !self.misses.is_empty() || self.bypass.is_some() {
            return Err("serial lookup has an outstanding transfer".into());
        }
        let action = self
            .lookup_for(0, Some(0), address, operation, cacheable)
            .unwrap_or(Action::Blocked);
        Ok(if action == Action::Access {
            self.complete_access(0)
        } else {
            action
        })
    }

    pub(super) fn ready(&self, stall: &Stall) -> bool {
        match stall {
            Stall::Mshr => self.misses.available(0),
            Stall::Fill(leader) => !self.waiting_for_fill(*leader),
            Stall::Bypass => self.bypass.is_none(),
            Stall::Drain => {
                self.misses.is_empty() && self.accesses.is_empty() && self.writebacks.is_empty()
            }
            Stall::Writeback(base) => self.writebacks.get(*base).is_none(),
            Stall::Replacement(base) => self
                .victim(*base)
                .is_some_and(|victim| self.can_evict(victim.dirty)),
        }
    }

    pub(super) fn lookup_for(
        &mut self,
        tx: usize,
        initiator: Option<super::SourceId>,
        address: u64,
        operation: Operation,
        cacheable: bool,
    ) -> Result<Action, Stall> {
        let size = operation.size();
        if cacheable && size > 0 && !address.is_multiple_of(size as u64) {
            return Ok(Action::Respond(ResponseResult::Fault(Fault::Misaligned)));
        }
        if self.read_only && operation.carries_write_data() {
            return Ok(Action::Respond(ResponseResult::Fault(
                Fault::InvalidMmioAccess,
            )));
        }
        if !self.ready(&Stall::Bypass) {
            return Err(Stall::Bypass);
        }
        if !cacheable {
            if !self.ready(&Stall::Drain) {
                return Err(Stall::Drain);
            }
            self.stats.bypasses += 1;
            self.bypass = Some(tx);
            return Ok(Action::Send(address, operation));
        }
        let offset = address as usize & (self.bytes - 1);
        let base = address - offset as u64;
        if size == 0 {
            return Ok(Action::Respond(ResponseResult::Fault(Fault::ZeroSize)));
        }
        if size > self.bytes - offset {
            return Ok(Action::Respond(ResponseResult::Fault(Fault::CrossesRoute)));
        }
        if let Some(leader) = self.misses.leader(base) {
            let demand = Demand {
                initiator,
                address,
                operation,
                miss: true,
            };
            let Ok(prefetch) = self.misses.merge(leader, tx, demand) else {
                self.stats.target_list_full += 1;
                return Err(Stall::Fill(leader));
            };
            self.stats.misses += 1;
            self.stats.merged += 1;
            self.stats.prefetch_merges += u64::from(prefetch);
            return Ok(Action::Merged(leader));
        }
        if !self.ready(&Stall::Writeback(base)) {
            self.stats.writeback_conflicts += 1;
            return Err(Stall::Writeback(base));
        }
        if let Some(way) = self.resident_way(base) {
            if let Some(leader) = self.misses.reserving(way) {
                self.stats.reserved_way_stalls += 1;
                return Err(Stall::Fill(leader));
            }
            self.stats.hits += 1;
            let tag_only = self.accesses.is_empty()
                && matches!(
                    operation,
                    Operation::Write { .. }
                        | Operation::Atomic {
                            kind: crate::memory::AtomicKind::StoreConditional,
                            ..
                        }
                );
            let line = self.lines[way].as_mut().unwrap();
            self.stats.prefetch_hits += u64::from(std::mem::take(&mut line.prefetched));
            self.accesses.insert(
                tx,
                (
                    way,
                    Demand {
                        initiator,
                        address,
                        operation,
                        miss: false,
                    },
                ),
            );
            if tag_only {
                return Ok(self.complete_access(tx));
            }
            return Ok(Action::Access);
        }
        if !self.ready(&Stall::Mshr) {
            self.stats.mshr_full += 1;
            return Err(Stall::Mshr);
        }
        let Some(Victim { way, dirty }) = self.victim(address) else {
            self.stats.reserved_way_stalls += 1;
            return Err(Stall::Replacement(base));
        };
        if !self.can_evict(dirty) {
            self.stats.writeback_full += 1;
            return Err(Stall::Replacement(base));
        }
        self.stats.misses += 1;
        self.stats.write_allocations += u64::from(operation.carries_write_data());
        self.misses.insert(
            tx,
            Miss {
                base,
                way,
                demands: vec![(
                    tx,
                    Demand {
                        initiator,
                        address,
                        operation,
                        miss: true,
                    },
                )],
            },
        );
        Ok(if dirty {
            let victim = self.remove_line(way).unwrap();
            let action = Action::Replace {
                fill: base,
                victim: victim.address,
                data: victim.data.clone(),
            };
            self.writebacks.push(victim);
            action
        } else {
            Action::Send(base, Operation::Read { size: self.bytes })
        })
    }

    pub(super) fn complete_access(&mut self, tx: usize) -> Action {
        let (way, demand) = self.accesses.remove(&tx).expect("pending data access");
        self.sequence += 1;
        let line = self.lines[way].as_mut().expect("reserved data line");
        self.replacement
            .touch(&mut line.replacement_rank, self.sequence);
        let offset = (demand.address - line.address) as usize;
        let bytes = &mut line.data[offset..offset + demand.operation.size()];
        let (result, written) =
            self.domain
                .access(demand.initiator, demand.address, &demand.operation, bytes);
        line.dirty |= written;
        if demand.miss {
            Action::Respond(result)
        } else {
            Action::HitRespond(result)
        }
    }

    pub fn complete_writeback(
        &mut self,
        address: u64,
        response: &ResponseResult,
    ) -> Result<(), TransferError> {
        self.writebacks.acknowledge(address, response)?;
        self.stats.writebacks += 1;
        self.stats.writeback_bytes += self.bytes as u64;
        Ok(())
    }

    pub(super) fn waiting_for_fill(&self, tx: usize) -> bool {
        self.misses.contains(tx)
    }

    pub fn complete(&mut self, response: ResponseResult) -> Result<Action, TransferError> {
        let (_, action) = self
            .complete_for(0, response)?
            .pop()
            .ok_or("missing serial response")?;
        Ok(if action == Action::Access {
            self.complete_access(0)
        } else {
            action
        })
    }

    pub(super) fn complete_for(
        &mut self,
        tx: usize,
        response: ResponseResult,
    ) -> Result<Vec<(usize, Action)>, TransferError> {
        if self.bypass == Some(tx) {
            self.bypass = None;
            return Ok(vec![(tx, Action::Respond(response))]);
        }
        let miss = self.misses.finish(tx, &response, self.bytes)?;
        match response {
            ResponseResult::Fault(fault) => Ok(miss
                .demands
                .into_iter()
                .map(|(id, _)| (id, Action::Respond(ResponseResult::Fault(fault))))
                .collect()),
            ResponseResult::ReadData(data) => {
                self.sequence += 1;
                self.remove_line(miss.way);
                self.lines[miss.way] = Some(Line {
                    prefetched: miss.demands.is_empty(),
                    address: miss.base,
                    data: data.into_vec(),
                    dirty: false,
                    replacement_rank: self.sequence,
                });
                self.stats.fill_bytes += self.bytes as u64;
                Ok(miss
                    .demands
                    .into_iter()
                    .map(|(id, demand)| {
                        self.accesses.insert(id, (miss.way, demand));
                        (id, Action::Access)
                    })
                    .collect())
            }
            _ => unreachable!("validated fill"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_fill_keeps_the_outstanding_mshr() {
        let mut model = Cache::new(4, 1, false).unwrap();
        let read = Operation::Read { size: 1 };
        assert!(matches!(
            model.lookup(0, read.clone(), true),
            Ok(Action::Send(..))
        ));
        assert!(
            model
                .complete(ResponseResult::ReadData(vec![0; 3].into()))
                .is_err()
        );
        assert!(model.lookup(4, read, true).is_err());
        assert_eq!(
            model
                .complete(ResponseResult::ReadData(vec![9; 4].into()))
                .unwrap(),
            Action::Respond(ResponseResult::ReadData(vec![9].into()))
        );
    }

    #[test]
    fn replacement_policy_survives_checkpoint_and_distinguishes_hits_from_inserts() {
        for (policy, evicted, retained) in [("fifo", 0, 4), ("lru", 4, 0)] {
            let config: Config = serde_json::from_value(serde_json::json!({
                "read_only":false,"start":0,"size_bytes":16,"line_bytes":4,"sets":1,"ways":2,
                "lookup_latency":1,"response_latency":0,"bypass_latency":0,
                "install_latency":0,"observe":[],
                "replacement":policy
            }))
            .unwrap();
            let mut model = Cache::configured(&config, Default::default()).unwrap();
            let read = Operation::Read { size: 1 };
            for address in [0, 4] {
                model.lookup(address, read.clone(), true).unwrap();
                model
                    .complete(ResponseResult::ReadData(vec![7; 4].into()))
                    .unwrap();
            }
            assert!(matches!(
                model.lookup(0, read.clone(), true),
                Ok(Action::HitRespond(_))
            ));
            let mut restored = Cache::configured(&config, Default::default()).unwrap();
            restored
                .restore(model.save().unwrap(), config.coverage())
                .unwrap();
            restored.lookup(8, read, true).unwrap();
            restored
                .complete(ResponseResult::ReadData(vec![9; 4].into()))
                .unwrap();
            assert_eq!(restored.observe(evicted), None);
            assert_eq!(restored.observe(retained), Some(7));
        }
    }

    #[test]
    fn config_rejects_empty_or_wrapping_coverage() {
        let config = |start, size_bytes| -> Config {
            serde_json::from_value(serde_json::json!({
                "read_only":false,"start":start,"size_bytes":size_bytes,"line_bytes":8,"sets":1,
                "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]
            }))
            .unwrap()
        };
        assert!(config(0, 0).validate().is_err());
        assert!(config(u64::MAX - 7, 8).validate().is_err());
        assert!(config(0, 8).validate().is_ok());
    }

    #[test]
    fn failed_prefetch_counts_one_merge_and_faults_every_waiter() {
        let mut cache = Cache::new(8, 1, false).unwrap();
        cache.misses = Mshrs::new(3, 2);
        assert!(cache.reserve_prefetch(1, 0));
        for tx in [2, 3] {
            assert_eq!(
                cache.lookup_for(tx, Some(0), 0, Operation::Read { size: 1 }, true),
                Ok(Action::Merged(1))
            );
        }
        let fault = ResponseResult::Fault(Fault::Unmapped);
        assert_eq!(
            cache.complete_for(1, fault.clone()).unwrap(),
            vec![
                (2, Action::Respond(fault.clone())),
                (3, Action::Respond(fault))
            ]
        );
        assert_eq!(cache.stats.prefetch_merges, 1);
        assert_eq!(cache.stats.merged, 2);
        assert_eq!(cache.stats.prefetch_hits + cache.stats.prefetch_unused, 0);
        assert_eq!(cache.observe(0), None);
        assert!(cache.reserve_prefetch(4, 0));
    }

    #[test]
    fn unused_prefetch_survives_failed_replacement_and_checkpoint() {
        let mut cache = Cache::new(8, 1, false).unwrap();
        cache.misses = Mshrs::new(3, 1);
        assert!(cache.reserve_prefetch(1, 0));
        cache
            .complete_for(1, ResponseResult::ReadData(vec![7; 8].into()))
            .unwrap();
        assert!(cache.reserve_prefetch(2, 8));
        cache
            .complete_for(2, ResponseResult::Fault(Fault::Unmapped))
            .unwrap();
        assert_eq!(cache.observe(0), Some(7));
        assert_eq!(cache.stats.prefetch_unused, 0);
        let saved = serde_json::to_vec(&cache.save().unwrap()).unwrap();
        let mut restored = Cache::new(8, 1, false).unwrap();
        restored.misses = Mshrs::new(3, 1);
        restored
            .restore(serde_json::from_slice(&saved).unwrap(), 0..16)
            .unwrap();
        assert_eq!(
            restored
                .lookup(0, Operation::Read { size: 1 }, true)
                .unwrap(),
            Action::HitRespond(ResponseResult::ReadData(vec![7].into()))
        );
        restored.invalidate_clean();
        assert_eq!(
            (restored.stats.prefetch_hits, restored.stats.prefetch_unused),
            (1, 0)
        );
        cache.invalidate_clean();
        cache.invalidate_clean();
        assert_eq!(
            (cache.stats.prefetch_hits, cache.stats.prefetch_unused),
            (0, 1)
        );
    }

    #[test]
    fn observation_preserves_statistics_and_the_next_victim() {
        let mut observed = Cache::new(4, 1, false).unwrap();
        let mut control = Cache::new(4, 1, false).unwrap();
        for cache in [&mut observed, &mut control] {
            cache
                .lookup(0, Operation::Write { data: vec![9] }, true)
                .unwrap();
            cache
                .complete(ResponseResult::ReadData(vec![0; 4].into()))
                .unwrap();
        }
        let stats = observed.stats.clone();
        assert_eq!(observed.observe(0), Some(9));
        assert_eq!(observed.observe(4), None);
        assert_eq!(observed.stats, stats);
        let next = Operation::Read { size: 1 };
        assert_eq!(
            observed.lookup(4, next.clone(), true).unwrap(),
            control.lookup(4, next, true).unwrap()
        );
        assert_eq!(observed.stats, control.stats);
    }

    #[test]
    fn dirty_scan_visits_each_way_once_and_restarts_after_a_store() {
        let mut cache = Cache::with_ways(4, 2, 2, false, Default::default()).unwrap();
        for addr in [4, 0, 8, 12] {
            cache
                .lookup(
                    addr,
                    Operation::Write {
                        data: vec![addr as u8],
                    },
                    true,
                )
                .unwrap();
            cache
                .complete(ResponseResult::ReadData(vec![0; 4].into()))
                .unwrap();
        }
        let mut scan = DirtyScan::default();
        let addresses: Vec<_> = std::iter::from_fn(|| cache.next_dirty(&mut scan))
            .map(|(address, _)| address)
            .collect();
        assert_eq!(addresses, [0, 8, 4, 12]);
        cache
            .lookup(0, Operation::Write { data: vec![42] }, true)
            .unwrap();
        assert_eq!(cache.next_dirty(&mut scan), Some((0, vec![42, 0, 0, 0])));
    }

    #[test]
    fn dirty_victim_survives_writeback_fault_and_failed_fill() {
        let mut cache = Cache::new(4, 1, false).unwrap();
        let read = Operation::Read { size: 1 };
        assert_eq!(
            cache
                .lookup(1, Operation::Write { data: vec![7] }, true)
                .unwrap(),
            Action::Send(0, Operation::Read { size: 4 })
        );
        assert_eq!(
            cache
                .complete(ResponseResult::ReadData(vec![0; 4].into()))
                .unwrap(),
            Action::Respond(ResponseResult::WriteAck)
        );
        assert_eq!(cache.observe(1), Some(7));
        assert_eq!(
            cache.lookup(4, read.clone(), true).unwrap(),
            Action::Replace {
                fill: 4,
                victim: 0,
                data: vec![0, 7, 0, 0],
            }
        );
        assert_eq!(
            cache
                .complete(ResponseResult::Fault(Fault::Unmapped))
                .unwrap(),
            Action::Respond(ResponseResult::Fault(Fault::Unmapped))
        );
        assert_eq!(cache.observe(4), None);
        assert_eq!(cache.observe(1), Some(7));
        assert_eq!(cache.lookup(1, read, true).unwrap(), Action::Blocked);
        let error = cache
            .complete_writeback(0, &ResponseResult::Fault(Fault::Unmapped))
            .unwrap_err();
        assert_eq!(error.writeback_address, Some(0));
        assert_eq!(cache.observe(1), Some(7));
        assert_eq!(cache.stats.writebacks, 0);
        assert!(cache.save().is_err());
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use crate::clock::Tick;
    use crate::memory::{
        CpuSource, FixedDevice, FixedTarget, Request, RunLimits, Source, SourceAction, SourceEvent,
        StopReason, System, TargetCompletion,
    };
    use std::num::NonZeroU64;

    struct Burst(Vec<(u64, Operation)>);
    impl Source for Burst {
        fn request_window(&self) -> std::num::NonZeroUsize {
            std::num::NonZeroUsize::new(self.0.len().max(1)).unwrap()
        }
        fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
            match event {
                SourceEvent::Wake => self
                    .0
                    .drain(..)
                    .enumerate()
                    .map(|(i, (address, operation))| SourceAction::Send {
                        at,
                        id: i as u64,
                        address: crate::address::PhysicalAddress(address),
                        operation,
                    })
                    .collect(),
                _ => vec![],
            }
        }
    }

    struct Stop;
    impl Source for Stop {
        fn on_event(&mut self, _: u64, _: SourceEvent) -> Vec<SourceAction> {
            vec![SourceAction::Exit(0)]
        }
    }

    struct FaultRam {
        fail_fill: bool,
        fail_write: bool,
    }
    impl FixedDevice for FaultRam {
        fn select_lane(&self, _: usize, _: &Request) -> Result<usize, Fault> {
            Ok(0)
        }
        fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
            NonZeroU64::new(3).unwrap()
        }
        fn complete(&mut self, _: Tick, _: usize, r: &Request) -> TargetCompletion {
            TargetCompletion::Respond(match &r.operation {
                Operation::Write { .. } if self.fail_write => {
                    ResponseResult::Fault(Fault::Unmapped)
                }
                Operation::Write { .. } => ResponseResult::WriteAck,
                _ if std::mem::take(&mut self.fail_fill) => ResponseResult::Fault(Fault::Unmapped),
                _ => ResponseResult::ReadData(vec![0; r.operation.size()].into()),
            })
        }
    }

    #[test]
    fn prefetch_policy_issues_only_same_page_ram_transfers() {
        use crate::memory::{Route, Target, fabric};
        for (policy, address, expected) in [
            ("previous_line", 16, Some(8)),
            ("next_line", 16, Some(24)),
            ("disabled", 16, None),
            ("previous_line", 4096, None),
            ("previous_line", 0, None),
            ("next_line", 4088, None),
        ] {
            let mut network = fabric::Network::default();
            network.entries.insert(0, fabric::Receiver::Cache(1));
            network.entries.insert(1, fabric::Receiver::Target(0));
            let mut system = System::new(vec![0, 1]).unwrap().with_network(network);
            system
                .mount(Route {
                    base: 0,
                    target: Target::FixedRam {
                        size_bytes: 8192,
                        latency: 4,
                        capacity: 2,
                        issue_interval: Tick(0),
                        bandwidth: None,
                    },
                })
                .unwrap();
            let config: Config = serde_json::from_value(serde_json::json!({
                "read_only":false,"start":0,"size_bytes":8192,"line_bytes":8,"sets":4,"mshrs":3,
                "lookup_latency":1,"response_latency":0,"bypass_latency":0,
                "install_latency":0,"observe":[],
                "prefetcher":policy
            }))
            .unwrap();
            system.add_cache(1, "data".into(), config, 1).unwrap();
            system
                .add_source(0, 0, Burst(vec![(address, Operation::Read { size: 1 })]))
                .unwrap();
            let run = system
                .run(RunLimits {
                    events: 100,
                    ticks: 100,
                })
                .unwrap();
            assert_eq!(run.stop, StopReason::Idle);
            assert_eq!(run.caches["data"].prefetches, u64::from(expected.is_some()));
            let addresses: Vec<_> = run
                .cache_transfers
                .iter()
                .map(|t| t.request.address.0)
                .collect();
            assert_eq!(
                addresses,
                std::iter::once(address).chain(expected).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn hit_response_does_not_charge_miss_response_latency() {
        struct Timed(Vec<SourceAction>);
        impl Source for Timed {
            fn request_window(&self) -> std::num::NonZeroUsize {
                self.0.len().try_into().unwrap()
            }
            fn on_event(&mut self, _: u64, _: SourceEvent) -> Vec<SourceAction> {
                std::mem::take(&mut self.0)
            }
        }
        let mut network = super::super::fabric::Network::default();
        network
            .entries
            .insert(0, super::super::fabric::Receiver::Cache(1));
        let mut system = System::new(vec![0, 1]).unwrap().with_network(network);
        let read = |at, id| SourceAction::Send {
            at,
            id,
            address: crate::address::PhysicalAddress(0),
            operation: Operation::Read { size: 4 },
        };
        system
            .add_source(0, 0, Timed(vec![read(0, 0), read(100, 1)]))
            .unwrap();
        system
            .mount(crate::memory::MemoryMount::device(
                crate::address::PhysicalAddress(0),
                8,
                FixedTarget::new(
                    &[1],
                    FaultRam {
                        fail_fill: false,
                        fail_write: false,
                    },
                )
                .unwrap(),
            ))
            .unwrap();
        let config: Config = serde_json::from_value(serde_json::json!({
            "read_only":false,"start":0,"size_bytes":8,"line_bytes":4,"sets":1,
            "lookup_latency":1,"response_latency":10,"bypass_latency":0,"install_latency":0,"observe":[]
        }))
        .unwrap();
        system.add_cache(1, "d".into(), config, 2).unwrap();
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 200,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Idle);
        let transaction = |id| {
            run.transactions
                .iter()
                .find(|transaction| transaction.request.id == id)
                .unwrap()
        };
        assert_eq!(
            transaction(1).completed_at.unwrap() - transaction(1).accepted_at.unwrap(),
            1
        );
        assert!(transaction(0).completed_at.unwrap() - transaction(0).accepted_at.unwrap() > 10);
    }
    #[test]
    fn failed_fill_does_not_reserve_data_array() {
        let mut network = super::super::fabric::Network::default();
        network
            .entries
            .insert(0, super::super::fabric::Receiver::Cache(1));
        let mut system = System::new(vec![0, 1]).unwrap().with_network(network);
        system
            .add_source(0, 0, Burst(vec![(0, Operation::Read { size: 1 })]))
            .unwrap();
        system
            .mount(crate::memory::MemoryMount::device(
                crate::address::PhysicalAddress(0),
                8,
                FixedTarget::new(
                    &[1],
                    FaultRam {
                        fail_fill: true,
                        fail_write: false,
                    },
                )
                .unwrap(),
            ))
            .unwrap();
        let config:Config = serde_json::from_value(serde_json::json!({
            "read_only":false,"start":0,"size_bytes":8,"line_bytes":4,"sets":1,
            "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[],
            "data_latency":100,"data_ports":{"ports":1,"issue_interval":100}
        })).unwrap();
        system.add_cache(1, "cache".into(), config, 1).unwrap();
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 1000,
            })
            .unwrap();
        assert_eq!(run.tick, 4);
        assert_eq!(run.caches["cache"].data_accesses, 0);
        assert!(
            run.transactions
                .iter()
                .any(|tx| tx.result == Some(ResponseResult::Fault(Fault::Unmapped)))
        );
    }

    fn system(
        levels: usize,
        slots: usize,
        requests: Burst,
        ram: FaultRam,
        other_at: u64,
        other: impl Source + 'static,
    ) -> System<'static> {
        let offers = requests.0.len();
        let mut network = super::super::fabric::Network::default();
        network
            .entries
            .insert(0, super::super::fabric::Receiver::Cache(2));
        for id in 2..levels + 1 {
            network
                .entries
                .insert(id, super::super::fabric::Receiver::Cache(id + 1));
        }
        let mut system = System::new((0..levels + 2).collect())
            .unwrap()
            .with_network(network);
        system.add_source(0, 0, requests).unwrap();
        system.add_source(1, other_at, other).unwrap();
        system
            .mount(crate::memory::MemoryMount::device(
                crate::address::PhysicalAddress(0),
                8,
                FixedTarget::new(&[1], ram).unwrap(),
            ))
            .unwrap();
        for level in 1..=levels {
            system
                .add_cache(
                    level + 1,
                    format!("L{level}"),
                    Config {
                        read_only: false,
                        start: 0,
                        size_bytes: 8,
                        line_bytes: 4,
                        sets: 1,
                        ways: slots,
                        demand_slots: slots,
                        mshrs: slots,
                        targets_per_mshr: slots,
                        writeback_slots: 1,
                        replacement: Replacement::default(),
                        prefetcher: Prefetcher::default(),

                        tag_ports: None,
                        data_ports: None,
                        data_latency: 0,
                        lookup_latency: 1,
                        response_latency: 0,
                        bypass_latency: 0,
                        install_latency: 0,
                        observe: vec![],
                    },
                    if level == 1 { offers } else { slots },
                )
                .unwrap();
        }
        system
    }

    #[test]
    fn dirty_eviction_preserves_reservation_until_another_initiator_writes() {
        use crate::clock::Tick;
        use crate::memory::{AtomicKind, AtomicWidth, Route, Target, fabric};
        struct Timeline(Vec<SourceAction>);
        impl Source for Timeline {
            fn request_window(&self) -> std::num::NonZeroUsize {
                self.0.len().try_into().unwrap()
            }
            fn on_event(&mut self, _: u64, _: SourceEvent) -> Vec<SourceAction> {
                std::mem::take(&mut self.0)
            }
        }
        let mut network = fabric::Network::default();
        network.entries.insert(0, fabric::Receiver::Cache(2));
        network.entries.insert(1, fabric::Receiver::Target(0));
        network.entries.insert(2, fabric::Receiver::Target(0));
        let mut system = System::new(vec![0, 1, 2]).unwrap().with_network(network);
        system
            .mount(Route {
                base: 0,
                target: Target::FixedRam {
                    size_bytes: 64,
                    latency: 2,
                    capacity: 2,
                    issue_interval: Tick(0),
                    bandwidth: None,
                },
            })
            .unwrap();
        let config: Config = serde_json::from_value(serde_json::json!({
            "read_only":false,"start":0,"size_bytes":64,"line_bytes":8,"sets":1,
            "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]
        })).unwrap();
        system.add_cache(2, "d".into(), config, 6).unwrap();
        let atom = |kind, operand| Operation::Atomic {
            kind,
            width: AtomicWidth::Double,
            operand,
        };
        let send = |at, id, address, operation| SourceAction::Send {
            at,
            id,
            address: crate::address::PhysicalAddress(address),
            operation,
        };
        system
            .add_source(
                0,
                0,
                Timeline(vec![
                    send(
                        0,
                        0,
                        0,
                        Operation::Write {
                            data: 4u64.to_le_bytes().to_vec(),
                        },
                    ),
                    send(10, 1, 0, atom(AtomicKind::LoadReserved, 0)),
                    send(20, 2, 8, Operation::Read { size: 8 }),
                    send(35, 3, 0, atom(AtomicKind::StoreConditional, 77)),
                    send(50, 4, 0, atom(AtomicKind::LoadReserved, 0)),
                    send(70, 5, 0, atom(AtomicKind::StoreConditional, 99)),
                ]),
            )
            .unwrap();
        system
            .add_source(
                1,
                0,
                Timeline(vec![send(60, 0, 7, Operation::Write { data: vec![0] })]),
            )
            .unwrap();
        let result = system
            .run(RunLimits {
                events: 500,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(result.stop, StopReason::Idle);
        assert!(result.caches["d"].writebacks > 0);
        for (id, value) in [(1, 4u64), (3, 0), (4, 77), (5, 1)] {
            let transaction = result
                .transactions
                .iter()
                .find(|tx| tx.request.source == 0 && tx.request.id == id)
                .unwrap();
            assert_eq!(
                transaction.result,
                Some(ResponseResult::ReadData(
                    value.to_le_bytes().to_vec().into()
                ))
            );
        }
        assert_eq!(
            result.layers["transactions"]["reservation_write_invalidations"],
            1
        );
    }

    #[test]
    fn merged_atomics_see_the_dirty_line_and_consume_its_reservation() {
        use crate::memory::{AtomicKind, AtomicWidth};
        let atomic = |kind, operand| {
            (
                0,
                Operation::Atomic {
                    kind,
                    width: AtomicWidth::Word,
                    operand,
                },
            )
        };
        let requests = Burst(vec![
            (
                0,
                Operation::Write {
                    data: u32::MAX.to_le_bytes().to_vec(),
                },
            ),
            atomic(AtomicKind::Add, 3),
            atomic(AtomicKind::LoadReserved, 0),
            atomic(AtomicKind::StoreConditional, 9),
            atomic(AtomicKind::StoreConditional, 11),
            (0, Operation::Read { size: 4 }),
        ]);
        let run = system(
            2,
            6,
            requests,
            FaultRam {
                fail_fill: false,
                fail_write: false,
            },
            0,
            Burst(vec![]),
        )
        .run(RunLimits {
            events: 250,
            ticks: 100,
        })
        .unwrap();
        assert_eq!(run.stop, StopReason::Idle);
        assert_eq!(run.caches["L1"].merged, 5);
        assert_eq!(run.caches["L2"].accepted, 1);
        for (tx, expected) in run.transactions[1..6].iter().zip([u32::MAX, 2, 0, 1, 9]) {
            assert_eq!(
                tx.result,
                Some(ResponseResult::ReadData(
                    expected.to_le_bytes().to_vec().into()
                ))
            );
        }
        let counts = &run.layers["transactions"];
        assert_eq!(counts["load_reserved"], 1);
        assert_eq!(counts["atomic_rmw"], 1);
        assert_eq!(counts["store_conditional_success"], 1);
        assert_eq!(counts["store_conditional_failure"], 1);
    }

    #[test]
    fn roi_cuts_through_two_in_flight_fills_without_resetting_the_cache() {
        struct Marker {
            boundary: Option<bool>,
        }
        impl Source for Marker {
            fn on_event(&mut self, at: u64, _: SourceEvent) -> Vec<SourceAction> {
                self.boundary = Some(at == 2);
                if at == 2 {
                    vec![SourceAction::WakeAt(6)]
                } else {
                    Vec::new()
                }
            }
        }
        impl CpuSource for Marker {
            fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
                self.boundary.take().map(|b| (b, Default::default()))
            }
        }
        let mut network = super::super::fabric::Network::default();
        network
            .entries
            .insert(0, super::super::fabric::Receiver::Cache(2));
        let mut system = System::new(vec![0, 1, 2]).unwrap().with_network(network);
        system
            .add_source(
                0,
                0,
                Burst(vec![
                    (0, Operation::Read { size: 1 }),
                    (4, Operation::Read { size: 1 }),
                ]),
            )
            .unwrap();
        system
            .add_cpu_source(1, 2, Marker { boundary: None })
            .unwrap();
        system
            .mount(crate::memory::MemoryMount::device(
                crate::address::PhysicalAddress(0),
                8,
                FixedTarget::new(
                    &[1],
                    FaultRam {
                        fail_fill: false,
                        fail_write: false,
                    },
                )
                .unwrap(),
            ))
            .unwrap();
        system
            .add_cache(
                2,
                "L1".into(),
                Config {
                    read_only: false,
                    start: 0,
                    size_bytes: 8,
                    line_bytes: 4,
                    sets: 1,
                    ways: 1,
                    lookup_latency: 1,
                    data_latency: 0,
                    response_latency: 0,
                    bypass_latency: 0,
                    install_latency: 0,
                    demand_slots: 1,
                    mshrs: 1,
                    targets_per_mshr: 1,
                    writeback_slots: 1,
                    replacement: Replacement::default(),
                    prefetcher: Prefetcher::default(),
                    tag_ports: None,
                    data_ports: None,
                    observe: vec![],
                },
                2,
            )
            .unwrap();
        let run = system
            .with_trace(false)
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        let cache = &run.region_layers[0]["cache/L1"];
        assert_eq!(
            (
                cache["accepted"],
                cache["responses"],
                cache["occupied_ticks"]
            ),
            (1, 1, 4)
        );
        assert_eq!(
            (run.caches["L1"].accepted, run.caches["L1"].responses),
            (2, 2)
        );
        assert!(run.transactions.is_empty());
    }

    #[test]
    fn drain_limit_preserves_exit_and_reports_accepted_debt() {
        for budget in [0, 100] {
            let run = system(
                1,
                1,
                Burst(vec![(0, Operation::Read { size: 1 })]),
                FaultRam {
                    fail_fill: false,
                    fail_write: false,
                },
                2,
                Stop,
            )
            .with_drain_budget(budget)
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
            assert_eq!(run.stop, StopReason::Exit(0));
            assert_eq!(run.measurement_end, 2);
            assert_eq!(run.drain_complete, budget > 0);
            assert_eq!(run.outstanding, usize::from(budget == 0));
            assert_eq!(run.tick, if budget == 0 { 2 } else { 4 });
            assert_eq!(run.layers["cache/L1"]["occupied_ticks"], 2);
            if budget == 0 {
                assert_eq!(run.transactions.len(), 2);
                assert_eq!(run.transactions[1].parent_id, Some(0));
                assert_eq!(
                    run.transactions[1].request.address,
                    crate::address::PhysicalAddress(0)
                );
            }
        }
    }

    #[test]
    fn fill_fault_releases_slot_and_accepted_retry_drains_after_stop() {
        let system = system(
            1,
            1,
            Burst(vec![(0, Operation::Read { size: 1 }); 3]),
            FaultRam {
                fail_fill: true,
                fail_write: false,
            },
            6,
            Stop,
        );
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert_eq!(run.tick, 8);
        assert_eq!(
            run.transactions[0].result,
            Some(ResponseResult::Fault(Fault::Unmapped))
        );
        assert_eq!(
            run.transactions[1].result,
            Some(ResponseResult::ReadData(vec![0].into()))
        );
        assert_eq!(run.transactions[2].accepted_at, None);
        assert_eq!(run.caches["L1"].fill_bytes, 4);
    }

    #[test]
    fn rejected_cache_head_holds_later_offers_until_its_grant() {
        let run = system(
            2,
            1,
            Burst(vec![(0, Operation::Read { size: 1 }); 3]),
            FaultRam {
                fail_fill: false,
                fail_write: false,
            },
            0,
            Burst(vec![]),
        )
        .run(RunLimits {
            events: 100,
            ticks: 100,
        })
        .unwrap();
        assert!(run.drain_complete);
        let reads = &run.transactions;
        assert_eq!(reads.len(), 3);
        assert_eq!(reads[0].attempts, [0]);
        assert_eq!(reads[1].attempts, [0, 5]);
        assert_eq!(reads[2].attempts, [5, 6]);
        assert_eq!(reads[2].retries, [6]);
        assert_eq!(run.caches["L1"].accepted, 3);
        assert_eq!(run.caches["L1"].rejected, 2);
        assert_eq!(run.caches["L2"].accepted, 1);
        assert_eq!(run.cache_transfers.len(), 2);
    }

    #[test]
    fn rejected_fill_retries_without_repeating_demand_or_installation() {
        let read = Burst(vec![(0, Operation::Read { size: 1 })]);
        let competing = Burst(vec![(4, Operation::Read { size: 1 })]);
        let system = system(
            1,
            1,
            read,
            FaultRam {
                fail_fill: false,
                fail_write: false,
            },
            0,
            competing,
        );
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Idle);
        assert_eq!((run.stats.rejected, run.stats.retries, run.tick), (1, 1, 6));
        assert_eq!(run.stats.accepted, 2);
        let cache = &run.caches["L1"];
        assert_eq!((cache.accepted, cache.misses, cache.fill_bytes), (1, 1, 4));
    }

    #[test]
    fn mmio_reads_bypass_cache_and_sample_each_completion() {
        let mut system = system(
            1,
            1,
            Burst(vec![
                (16, Operation::Read { size: 8 }),
                (16, Operation::Read { size: 8 }),
            ]),
            FaultRam {
                fail_fill: false,
                fail_write: false,
            },
            100,
            Burst(vec![]),
        );
        system
            .mount(crate::memory::MemoryMount::device(
                crate::address::PhysicalAddress(16),
                16,
                FixedTarget::new(
                    &[1],
                    crate::timer::Mmio {
                        timer: std::rc::Rc::new(std::cell::RefCell::new(crate::timer::Timer::new(
                            NonZeroU64::new(1).unwrap(),
                        ))),
                        latency: NonZeroU64::new(3).unwrap(),
                    },
                )
                .unwrap(),
            ))
            .unwrap();
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(
            run.transactions[0].result,
            Some(ResponseResult::ReadData(4u64.to_le_bytes().to_vec().into()))
        );
        assert_eq!(
            run.transactions[1].result,
            Some(ResponseResult::ReadData(8u64.to_le_bytes().to_vec().into()))
        );
        let cache = &run.caches["L1"];
        assert_eq!(
            (cache.bypasses, cache.hits, cache.misses, cache.fill_bytes),
            (2, 0, 0, 0)
        );
    }

    #[test]
    fn writeback_fault_while_draining_preserves_exit_and_measurement() {
        let requests = Burst(vec![
            (0, Operation::Write { data: vec![1] }),
            (4, Operation::Read { size: 1 }),
        ]);
        let system = system(
            1,
            1,
            requests,
            FaultRam {
                fail_fill: false,
                fail_write: true,
            },
            6,
            Stop,
        );
        let run = system
            .run(RunLimits {
                events: 100,
                ticks: 100,
            })
            .unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert_eq!(run.measurement_end, 6);
        assert!(!run.drain_complete);
        let error = run.failure.unwrap();
        assert_eq!(
            (error.component.as_str(), error.source, error.id),
            ("L1", 0, 1)
        );
        assert_eq!((error.address, error.writeback_address), (4, Some(0)));
        assert!(!run.transactions.is_empty());
    }
    #[test]
    fn nested_fill_debt_survives_hard_budget_and_drains_on_stop() {
        for hard in [true, false] {
            let run = system(
                2,
                1,
                Burst(vec![(0, Operation::Read { size: 1 })]),
                FaultRam {
                    fail_fill: true,
                    fail_write: false,
                },
                3,
                Stop,
            )
            .run(RunLimits {
                events: 200,
                ticks: if hard { 2 } else { 100 },
            })
            .unwrap();
            if hard {
                assert_eq!(run.stop, StopReason::TickLimit);
                assert_eq!(run.transactions.len(), 3);
                assert_eq!(run.transactions[2].parent_source, Some(2));
                assert_eq!(
                    run.transactions[2].parent_id,
                    Some(run.transactions[1].request.id)
                );
                assert!(!run.drain_complete);
            } else {
                assert_eq!(run.stop, StopReason::Exit(0));
                assert_eq!((run.measurement_end, run.tick), (3, 5));
                assert!(run.drain_complete);
                assert_eq!(
                    run.transactions[0].result,
                    Some(ResponseResult::Fault(Fault::Unmapped))
                );
            }
        }
    }

    #[test]
    fn nested_writeback_fault_identifies_shared_cache_after_exit() {
        let run = system(
            2,
            1,
            Burst(vec![
                (0, Operation::Write { data: vec![1] }),
                (4, Operation::Read { size: 1 }),
                (0, Operation::Read { size: 1 }),
                (4, Operation::Read { size: 1 }),
            ]),
            FaultRam {
                fail_fill: false,
                fail_write: true,
            },
            19,
            Stop,
        )
        .run(RunLimits {
            events: 200,
            ticks: 100,
        })
        .unwrap();
        assert_eq!(run.stop, StopReason::Exit(0));
        assert!(!run.drain_complete);
        let failure = run.failure.unwrap();
        assert_eq!(failure.component, "L2");
        assert_eq!(failure.writeback_address, Some(0));
        assert_eq!(run.measurement_end, 19);
    }
    #[test]
    fn merged_fill_fault_is_delivered_to_every_target_during_drain() {
        for hard in [false, true] {
            let run = system(
                1,
                3,
                Burst(vec![
                    (0, Operation::Read { size: 1 }),
                    (1, Operation::Write { data: vec![42] }),
                    (4, Operation::Read { size: 1 }),
                ]),
                FaultRam {
                    fail_fill: true,
                    fail_write: false,
                },
                2,
                Stop,
            )
            .run(RunLimits {
                events: 100,
                ticks: if hard { 1 } else { 100 },
            })
            .unwrap();
            assert_eq!(run.transactions[1].merged_into, Some((0, 0)));
            assert_eq!(run.caches["L1"].merged, 1);
            if hard {
                assert_eq!(run.stop, StopReason::TickLimit);
                assert_eq!(run.outstanding, 3);
                assert!(!run.drain_complete);
            } else {
                assert_eq!(run.stop, StopReason::Exit(0));
                assert_eq!((run.measurement_end, run.tick), (2, 7));
                assert!(run.drain_complete);
                for tx in &run.transactions[..2] {
                    assert_eq!(tx.result, Some(ResponseResult::Fault(Fault::Unmapped)));
                }
                assert_eq!(
                    run.transactions[2].result,
                    Some(ResponseResult::ReadData(vec![0].into()))
                );
            }
        }
    }
}

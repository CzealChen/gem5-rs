//! Direct-mapped blocking L1. The caller schedules lookup/response delays and
//! transports each returned downstream request before calling complete.
use super::{Fault, Operation, ResponseResult};

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub read_only: bool,
    pub start: u64,
    pub size_bytes: u64,
    pub line_bytes: usize,
    pub sets: usize,
    pub lookup_latency: u64,
    pub response_latency: u64,
    pub bypass_latency: u64,
    pub install_latency: u64,
    pub observe: Vec<u64>,
}

struct Line {
    address: u64,
    data: Vec<u8>,
    dirty: bool,
}

struct Demand {
    address: u64,
    operation: Operation,
}

enum Pending {
    Bypass,
    Writeback(Demand),
    Fill(Demand),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Send(u64, Operation),
    Respond(ResponseResult),
}

#[derive(Clone, Default, Debug, PartialEq, Eq, serde::Serialize)]
pub struct CacheStats {
    pub accepted: u64,
    pub rejected: u64,
    pub occupied_ticks: u64,
    pub hits: u64,
    pub misses: u64,
    pub bypasses: u64,
    pub write_allocations: u64,
    pub writebacks: u64,
    pub fill_bytes: u64,
    pub writeback_bytes: u64,
}

pub struct L1 {
    lines: Vec<Option<Line>>,
    bytes: usize,
    read_only: bool,
    pending: Option<Pending>,
    pub stats: CacheStats,
}

impl L1 {
    pub fn new(bytes: usize, sets: usize, read_only: bool) -> Result<Self, String> {
        if !bytes.is_power_of_two() || !sets.is_power_of_two() {
            return Err("L1 line bytes and sets must be powers of two".into());
        }
        Ok(Self {
            lines: (0..sets).map(|_| None).collect(),
            bytes,
            read_only,
            pending: None,
            stats: CacheStats::default(),
        })
    }

    fn locate(&self, address: u64) -> (usize, u64, usize) {
        let offset = address as usize & (self.bytes - 1);
        let set = (address / self.bytes as u64) as usize & (self.lines.len() - 1);
        (set, address - offset as u64, offset)
    }

    pub fn observe(&self, address: u64) -> Option<u8> {
        let (set, base, offset) = self.locate(address);
        self.lines[set]
            .as_ref()
            .filter(|line| line.address == base)
            .map(|line| line.data[offset])
    }

    pub fn lookup(
        &mut self,
        address: u64,
        operation: Operation,
        cacheable: bool,
    ) -> Result<Action, String> {
        if self.pending.is_some() {
            return Err("L1 lookup while a downstream transfer is outstanding".into());
        }
        if self.read_only && matches!(operation, Operation::Write { .. }) {
            return Ok(Action::Respond(ResponseResult::Fault(
                Fault::InvalidMmioAccess,
            )));
        }
        if !cacheable {
            self.stats.bypasses += 1;
            self.pending = Some(Pending::Bypass);
            return Ok(Action::Send(address, operation));
        }
        let (set, base, offset) = self.locate(address);
        if operation.size() == 0 {
            return Ok(Action::Respond(ResponseResult::Fault(Fault::ZeroSize)));
        }
        if operation.size() > self.bytes - offset {
            return Ok(Action::Respond(ResponseResult::Fault(Fault::CrossesRoute)));
        }
        if let Some(line) = &mut self.lines[set]
            && line.address == base
        {
            self.stats.hits += 1;
            return Ok(Self::access(line, offset, operation));
        }
        self.stats.misses += 1;
        self.stats.write_allocations += u64::from(matches!(operation, Operation::Write { .. }));
        let demand = Demand { address, operation };
        if let Some(line) = &self.lines[set]
            && line.dirty
        {
            self.pending = Some(Pending::Writeback(demand));
            return Ok(Action::Send(
                line.address,
                Operation::Write {
                    data: line.data.clone(),
                },
            ));
        }
        Ok(self.fill(demand))
    }

    fn access(line: &mut Line, offset: usize, operation: Operation) -> Action {
        let bytes = &mut line.data[offset..offset + operation.size()];
        Action::Respond(match operation {
            Operation::Read { .. } | Operation::Fetch { .. } => {
                ResponseResult::ReadData(bytes.to_vec())
            }
            Operation::Write { data } => {
                bytes.copy_from_slice(&data);
                line.dirty = true;
                ResponseResult::WriteAck
            }
        })
    }

    fn fill(&mut self, demand: Demand) -> Action {
        let (_, base, _) = self.locate(demand.address);
        self.pending = Some(Pending::Fill(demand));
        Action::Send(base, Operation::Read { size: self.bytes })
    }

    pub fn complete(&mut self, response: ResponseResult) -> Result<Action, String> {
        match self
            .pending
            .take()
            .ok_or("unexpected L1 downstream response")?
        {
            Pending::Bypass => Ok(Action::Respond(response)),
            Pending::Writeback(demand) => {
                let (set, _, _) = self.locate(demand.address);
                let line = self.lines[set].as_mut().expect("writeback victim");
                if response != ResponseResult::WriteAck {
                    return Err(format!(
                        "L1 writeback at {:#x} for demand at {:#x} failed: {response:?}",
                        line.address, demand.address
                    ));
                }
                line.dirty = false;
                self.stats.writebacks += 1;
                self.stats.writeback_bytes += self.bytes as u64;
                Ok(self.fill(demand))
            }
            Pending::Fill(demand) => match response {
                ResponseResult::Fault(_) => Ok(Action::Respond(response)),
                ResponseResult::ReadData(data) if data.len() == self.bytes => {
                    let (set, base, offset) = self.locate(demand.address);
                    let line = self.lines[set].insert(Line {
                        address: base,
                        data,
                        dirty: false,
                    });
                    self.stats.fill_bytes += self.bytes as u64;
                    Ok(Self::access(line, offset, demand.operation))
                }
                _ => Err("invalid L1 fill response".into()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_victim_survives_writeback_fault_and_failed_fill() {
        let mut cache = L1::new(4, 1, false).unwrap();
        let read = Operation::Read { size: 1 };
        assert_eq!(
            cache
                .lookup(1, Operation::Write { data: vec![7] }, true)
                .unwrap(),
            Action::Send(0, Operation::Read { size: 4 })
        );
        assert_eq!(
            cache
                .complete(ResponseResult::ReadData(vec![0; 4]))
                .unwrap(),
            Action::Respond(ResponseResult::WriteAck)
        );
        assert_eq!(cache.observe(1), Some(7));
        for fail in [true, false] {
            assert_eq!(
                cache.lookup(4, read.clone(), true).unwrap(),
                Action::Send(
                    0,
                    Operation::Write {
                        data: vec![0, 7, 0, 0]
                    }
                )
            );
            if fail {
                assert!(
                    cache
                        .complete(ResponseResult::Fault(Fault::Unmapped))
                        .unwrap_err()
                        .contains("writeback at 0x0 for demand at 0x4")
                );
            } else {
                assert_eq!(
                    cache.complete(ResponseResult::WriteAck).unwrap(),
                    Action::Send(4, Operation::Read { size: 4 })
                );
                assert_eq!(
                    cache
                        .complete(ResponseResult::Fault(Fault::Unmapped))
                        .unwrap(),
                    Action::Respond(ResponseResult::Fault(Fault::Unmapped))
                );
            }
        }
        assert_eq!(cache.observe(4), None);
        assert_eq!(
            cache.lookup(1, read, true).unwrap(),
            Action::Respond(ResponseResult::ReadData(vec![7]))
        );
        assert_eq!(cache.stats.writebacks, 1);
    }
}

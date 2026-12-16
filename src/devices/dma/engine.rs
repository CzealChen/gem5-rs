use crate::{
    address::PhysicalAddress,
    memory::{Operation, Response, ResponseResult, SourceAction},
};
use std::{collections::BTreeMap, num::NonZeroUsize, ops::Range};

pub(crate) const MAX_TRANSFER_BYTES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u64)]
pub enum Status {
    Idle = 0,
    Busy = 1,
    Done = 2,
    Error = 3,
    Reset = 4,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[repr(u64)]
pub enum Error {
    None = 0,
    ZeroLength = 1,
    OutsideShared = 2,
    Overlap = 3,
    Transaction = 4,
    RequestId = 5,
    Stopped = 6,
}

#[derive(Clone, Copy)]
struct Chunk {
    offset: u64,
    size: u64,
    write: bool,
}

enum Phase {
    Idle,
    Copying,
    Draining(Status, Error),
    Finished(Status, Error),
}

pub(crate) struct Engine {
    shared: Range<u64>,
    window: NonZeroUsize,
    phase: Phase,
    source: u64,
    destination: u64,
    length: u64,
    next_offset: u64,
    next_id: u64,
    pending: BTreeMap<u64, Chunk>,
    written: BTreeMap<u64, u64>,
    cancel_pending: bool,
    stopped: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct DrainedEngine {
    status: Status,
    error: Error,
    next_id: u64,
    written: BTreeMap<u64, u64>,
}

impl Engine {
    pub(super) fn save(&self) -> Result<DrainedEngine, String> {
        if self.status() == Status::Busy
            || !self.pending.is_empty()
            || self.cancel_pending
            || self.stopped
        {
            return Err("DMA engine is not drained".into());
        }
        Ok(DrainedEngine {
            status: self.status(),
            error: self.error(),
            next_id: self.next_id,
            written: self.written.clone(),
        })
    }

    pub(super) fn restore(&mut self, saved: DrainedEngine) -> Result<(), String> {
        let mut previous = None;
        for (&start, &end) in &saved.written {
            if start >= end
                || end > self.shared.end - self.shared.start
                || previous.is_some_and(|p| p >= start)
            {
                return Err("invalid DMA completion ranges".into());
            }
            previous = Some(end);
        }
        let phase = match (saved.status, saved.error) {
            (Status::Idle, Error::None) if saved.written.is_empty() => Phase::Idle,
            (Status::Done | Status::Reset, Error::None) => {
                Phase::Finished(saved.status, saved.error)
            }
            (Status::Error, Error::None) => return Err("missing DMA error".into()),
            (Status::Error, error) => Phase::Finished(Status::Error, error),
            _ => return Err("invalid drained DMA status".into()),
        };
        *self = Self {
            phase,
            next_id: saved.next_id,
            written: saved.written,
            ..Self::new(self.shared.clone(), self.window)
        };
        Ok(())
    }

    pub fn new(shared: Range<u64>, window: NonZeroUsize) -> Self {
        Self {
            shared,
            window,
            phase: Phase::Idle,
            source: 0,
            destination: 0,
            length: 0,
            next_offset: 0,
            next_id: 0,
            pending: BTreeMap::new(),
            written: BTreeMap::new(),
            cancel_pending: false,
            stopped: false,
        }
    }

    pub const fn window(&self) -> NonZeroUsize {
        self.window
    }

    pub const fn status(&self) -> Status {
        match self.phase {
            Phase::Idle => Status::Idle,
            Phase::Copying | Phase::Draining(..) => Status::Busy,
            Phase::Finished(status, _) => status,
        }
    }

    pub const fn error(&self) -> Error {
        match self.phase {
            Phase::Finished(_, error) => error,
            _ => Error::None,
        }
    }

    pub fn start(&mut self, source: u64, destination: u64, length: u64) {
        self.written.clear();
        let within_shared = |start: u64| {
            self.shared.contains(&start)
                && start
                    .checked_add(length)
                    .is_some_and(|end| end <= self.shared.end)
        };
        self.phase = if self.stopped {
            Phase::Finished(Status::Error, Error::Stopped)
        } else if length == 0 {
            Phase::Finished(Status::Error, Error::ZeroLength)
        } else if !within_shared(source) || !within_shared(destination) {
            Phase::Finished(Status::Error, Error::OutsideShared)
        } else if source.abs_diff(destination) < length {
            Phase::Finished(Status::Error, Error::Overlap)
        } else {
            self.source = source;
            self.destination = destination;
            self.length = length;
            self.next_offset = 0;
            Phase::Copying
        };
    }

    fn abort(&mut self, status: Status, error: Error) {
        if matches!(self.phase, Phase::Copying) {
            self.phase = Phase::Draining(status, error);
            self.cancel_pending = !self.pending.is_empty();
            self.settle();
        }
    }

    pub fn stop(&mut self) {
        self.stopped = true;
        self.abort(Status::Error, Error::Stopped);
    }

    pub fn reset(&mut self) {
        match self.phase {
            Phase::Copying | Phase::Draining(..) => {
                self.phase = Phase::Draining(Status::Reset, Error::None);
                self.cancel_pending = !self.pending.is_empty();
                self.settle();
            }
            _ => {
                self.phase = Phase::Idle;
                self.written.clear();
            }
        }
    }

    pub fn completed_ranges(&self) -> impl Iterator<Item = Range<u64>> + '_ {
        self.written.iter().map(|(&start, &end)| start..end)
    }

    fn record_write(&mut self, chunk: Chunk) {
        let mut start = chunk.offset;
        let mut end = start + chunk.size;
        if let Some((&previous, &previous_end)) = self.written.range(..start).next_back()
            && previous_end == start
        {
            self.written.remove(&previous);
            start = previous;
        }
        if let Some(next) = self.written.remove(&end) {
            end = next;
        }
        self.written.insert(start, end);
    }

    fn settle(&mut self) {
        if !self.pending.is_empty() {
            return;
        }
        match self.phase {
            Phase::Draining(status, error) => self.phase = Phase::Finished(status, error),
            Phase::Copying if self.next_offset == self.length => {
                self.phase = Phase::Finished(Status::Done, Error::None);
            }
            _ => (),
        }
    }

    pub fn withdraw(&mut self, id: u64) {
        assert!(self.pending.remove(&id).is_some());
        self.settle();
    }

    fn offer(
        &mut self,
        at: u64,
        chunk: Chunk,
        address: u64,
        operation: Operation,
        actions: &mut Vec<SourceAction>,
    ) {
        let Some(next) = self.next_id.checked_add(1) else {
            self.abort(Status::Error, Error::RequestId);
            return;
        };
        let id = std::mem::replace(&mut self.next_id, next);
        self.pending.insert(id, chunk);
        actions.push(SourceAction::Send {
            at,
            id,
            address: PhysicalAddress(address),
            operation,
        });
    }

    pub fn advance(&mut self, at: u64, response: Option<Response>) -> Vec<SourceAction> {
        let mut actions = Vec::new();
        if let Some(response) = response {
            let mut chunk = self.pending.remove(&response.id).expect("live DMA request");
            match (chunk.write, response.result) {
                (true, ResponseResult::WriteAck) => self.record_write(chunk),
                (false, ResponseResult::ReadData(bytes)) if bytes.len() as u64 == chunk.size => {
                    if matches!(self.phase, Phase::Copying) {
                        chunk.write = true;
                        self.offer(
                            at,
                            chunk,
                            self.destination + chunk.offset,
                            Operation::Write {
                                data: bytes.into_vec(),
                            },
                            &mut actions,
                        );
                    }
                }
                _ => self.abort(Status::Error, Error::Transaction),
            }
        }
        while matches!(self.phase, Phase::Copying)
            && self.pending.len() < self.window.get()
            && self.next_offset < self.length
        {
            let offset = self.next_offset;
            let from = self.source + offset;
            let to = self.destination + offset;
            let remaining = self.length - offset;
            let size = [MAX_TRANSFER_BYTES as u64, 4, 2, 1]
                .into_iter()
                .find(|&size| {
                    size <= remaining && from.is_multiple_of(size) && to.is_multiple_of(size)
                })
                .unwrap();
            self.next_offset += size;
            self.offer(
                at,
                Chunk {
                    offset,
                    size,
                    write: false,
                },
                from,
                Operation::Read {
                    size: size as usize,
                },
                &mut actions,
            );
        }
        if std::mem::take(&mut self.cancel_pending) {
            actions.push(SourceAction::CancelPending);
        }
        self.settle();
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_during_error_drain_finishes_with_reset_status() {
        let mut engine = Engine::new(0..64, NonZeroUsize::new(2).unwrap());
        engine.start(0, 32, 16);
        let actions = engine.advance(0, None);
        let [
            SourceAction::Send { id: first, .. },
            SourceAction::Send { id: second, .. },
        ] = actions.as_slice()
        else {
            panic!("expected two reads");
        };
        engine.advance(
            1,
            Some(Response {
                source: 0,
                id: *first,
                result: ResponseResult::Fault(crate::memory::Fault::Unmapped),
            }),
        );
        assert_eq!(engine.status(), Status::Busy);
        engine.reset();
        assert_eq!(engine.status(), Status::Busy);
        engine.advance(
            2,
            Some(Response {
                source: 0,
                id: *second,
                result: ResponseResult::ReadData(vec![0; 8].into()),
            }),
        );
        assert_eq!(
            (engine.status() as u64, engine.error() as u64),
            (Status::Reset as u64, Error::None as u64)
        );
    }
}

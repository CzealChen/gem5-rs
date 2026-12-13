pub(crate) mod engine;
pub use engine::{Error, Status};

use crate::{
    address::PhysicalAddress,
    clock::Tick,
    memory::{
        Fault, FixedDevice, Operation, Request, ResponseResult, Source, SourceAction, SourceEvent,
        SourceId, TargetCompletion,
    },
};
use engine::Engine;
use std::{
    cell::{Cell, RefCell},
    num::{NonZeroU64, NonZeroUsize},
    ops::Range,
    rc::Rc,
};

#[derive(Clone, Copy)]
pub struct Config {
    pub shared_start: PhysicalAddress,
    pub shared_bytes: u64,
    pub window: NonZeroUsize,
}

impl Config {
    pub fn shared(self) -> Result<Range<u64>, String> {
        self.shared_start
            .0
            .checked_add(self.shared_bytes)
            .filter(|&end| end > self.shared_start.0)
            .map(|end| self.shared_start.0..end)
            .ok_or_else(|| {
                "DMA shared window requires a positive size and a representable end".into()
            })
    }
}

#[derive(Clone, Copy)]
#[repr(u64)]
pub enum Register {
    Source = 0,
    Destination = 8,
    Length = 16,
    Command = 24,
    Status = 32,
    Error = 40,
    RangeCount = 48,
    RangeIndex = 56,
    RangeOffset = 64,
    RangeLength = 72,
}

impl Register {
    pub const SPAN: usize = Self::RangeLength as usize + size_of::<u64>();

    fn at(offset: usize) -> Option<Self> {
        [
            Self::Source,
            Self::Destination,
            Self::Length,
            Self::Command,
            Self::Status,
            Self::Error,
            Self::RangeCount,
            Self::RangeIndex,
            Self::RangeOffset,
            Self::RangeLength,
        ]
        .into_iter()
        .find(|&register| register as usize == offset)
    }
}

pub const START: u64 = 1;
pub const ACKNOWLEDGE: u64 = 2;
pub const RESET: u64 = 3;

pub fn abi() -> std::collections::BTreeMap<&'static str, u64> {
    [
        ("span", Register::SPAN as u64),
        ("source", Register::Source as u64),
        ("destination", Register::Destination as u64),
        ("length", Register::Length as u64),
        ("command", Register::Command as u64),
        ("status", Register::Status as u64),
        ("error", Register::Error as u64),
        ("range_count", Register::RangeCount as u64),
        ("range_index", Register::RangeIndex as u64),
        ("range_offset", Register::RangeOffset as u64),
        ("range_length", Register::RangeLength as u64),
        ("start", START),
        ("acknowledge", ACKNOWLEDGE),
        ("reset", RESET),
        ("idle", Status::Idle as u64),
        ("busy", Status::Busy as u64),
        ("done", Status::Done as u64),
        ("failed", Status::Error as u64),
        ("reset_done", Status::Reset as u64),
        ("error_none", Error::None as u64),
        ("error_zero_length", Error::ZeroLength as u64),
        ("error_outside_shared", Error::OutsideShared as u64),
        ("error_overlap", Error::Overlap as u64),
        ("error_transaction", Error::Transaction as u64),
        ("error_request_id", Error::RequestId as u64),
        ("error_stopped", Error::Stopped as u64),
    ]
    .into_iter()
    .collect()
}

struct Registers {
    source: u64,
    destination: u64,
    length: u64,
    range_index: usize,
    engine: Engine,
    irq: Rc<Cell<bool>>,
    plic: Option<super::PlicInput>,
}

impl Registers {
    fn set_irq(&self, high: bool) {
        self.irq.set(high);
        if let Some(input) = &self.plic {
            input.set(high);
        }
    }

    fn publish(&self, before: Status) {
        let after = self.engine.status();
        if before != after && matches!(after, Status::Done | Status::Error | Status::Reset) {
            self.set_irq(true);
        }
    }
}

#[derive(Clone)]
pub struct MemoryMover {
    state: Rc<RefCell<Registers>>,
}

impl MemoryMover {
    pub fn new(config: Config) -> Result<Self, String> {
        Ok(Self {
            state: Rc::new(RefCell::new(Registers {
                source: 0,
                destination: 0,
                length: 0,
                range_index: 0,
                engine: Engine::new(config.shared()?, config.window),
                irq: Rc::new(Cell::new(false)),
                plic: None,
            })),
        })
    }

    pub fn mmio(&self, source: SourceId, latency: NonZeroU64) -> impl FixedDevice + use<> {
        Mmio {
            device: self.clone(),
            source,
            latency,
            wake: false,
        }
    }

    pub fn source(&self) -> impl Source + use<> {
        Requestor {
            device: self.clone(),
        }
    }

    pub(crate) fn connect_plic(&self, input: super::PlicInput) {
        self.state.borrow_mut().plic = Some(input);
    }

    pub(crate) fn interrupt(&self) -> Rc<Cell<bool>> {
        self.state.borrow().irq.clone()
    }

    pub fn interrupt_pending(&self) -> bool {
        self.state.borrow().irq.get()
    }

    pub fn status(&self) -> Status {
        self.state.borrow().engine.status()
    }

    pub fn completed_ranges(&self) -> Vec<Range<u64>> {
        self.state.borrow().engine.completed_ranges().collect()
    }
}

struct Requestor {
    device: MemoryMover,
}

impl Source for Requestor {
    fn is_reactive(&self) -> bool {
        true
    }

    fn request_window(&self) -> NonZeroUsize {
        self.device.state.borrow().engine.window()
    }

    fn has_pending_work(&self) -> bool {
        self.device.status() == Status::Busy
    }

    fn on_stop(&mut self) {
        let mut state = self.device.state.borrow_mut();
        let before = state.engine.status();
        state.engine.stop();
        state.publish(before);
    }

    fn on_withdraw(&mut self, _: Tick, id: u64) {
        let mut state = self.device.state.borrow_mut();
        let before = state.engine.status();
        state.engine.withdraw(id);
        state.publish(before);
    }

    fn on_event(&mut self, at: u64, event: SourceEvent) -> Vec<SourceAction> {
        let mut state = self.device.state.borrow_mut();
        let before = state.engine.status();
        let actions = state.engine.advance(
            at,
            match event {
                SourceEvent::Wake => None,
                SourceEvent::Response(response) => Some(response),
            },
        );
        state.publish(before);
        actions
    }
}

struct Mmio {
    device: MemoryMover,
    source: SourceId,
    latency: NonZeroU64,
    wake: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct DmaState {
    source: u64,
    destination: u64,
    length: u64,
    range_index: usize,
    irq: bool,
    engine: engine::DrainedEngine,
}

impl FixedDevice for Mmio {
    fn checkpoint_source(&self) -> Option<SourceId> {
        Some(self.source)
    }

    fn save_device(&self) -> Result<crate::memory::DeviceState, String> {
        if self.wake {
            return Err("DMA wake pending".into());
        }
        let state = self.device.state.borrow();
        Ok(crate::memory::DeviceState::Dma(Box::new(DmaState {
            source: state.source,
            destination: state.destination,
            length: state.length,
            range_index: state.range_index,
            irq: state.irq.get(),
            engine: state.engine.save()?,
        })))
    }

    fn restore_device(&mut self, saved: crate::memory::DeviceState) -> Result<(), String> {
        let crate::memory::DeviceState::Dma(saved) = saved else {
            return Err("expected DMA checkpoint".into());
        };
        let mut state = self.device.state.borrow_mut();
        state.engine.restore(saved.engine)?;
        state.source = saved.source;
        state.destination = saved.destination;
        state.length = saved.length;
        state.range_index = saved.range_index;
        state.set_irq(saved.irq);
        Ok(())
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        let register = Register::at(offset).ok_or(Fault::InvalidMmioAccess)?;
        match (&request.operation, register) {
            (Operation::Read { size: 8 }, register) if !matches!(register, Register::Command) => {
                Ok(0)
            }
            (
                Operation::Write { data },
                Register::Source
                | Register::Destination
                | Register::Length
                | Register::RangeIndex
                | Register::Command,
            ) if data.len() == 8 => Ok(0),
            _ => Err(Fault::InvalidMmioAccess),
        }
    }

    fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
        self.latency
    }

    fn take_source_wake(&mut self) -> Option<SourceId> {
        std::mem::take(&mut self.wake).then_some(self.source)
    }

    fn complete(&mut self, _: Tick, offset: usize, request: &Request) -> TargetCompletion {
        let mut state = self.device.state.borrow_mut();
        let register = Register::at(offset).unwrap();
        let before = state.engine.status();
        let response = match &request.operation {
            Operation::Write { data } => {
                let value = u64::from_le_bytes(data.as_slice().try_into().unwrap());
                match register {
                    Register::Source => state.source = value,
                    Register::Destination => state.destination = value,
                    Register::Length => state.length = value,
                    Register::RangeIndex => {
                        state.range_index = usize::try_from(value).unwrap_or(usize::MAX)
                    }
                    Register::Command => match value {
                        START if before != Status::Busy => {
                            state.set_irq(false);
                            state.range_index = 0;
                            let (source, destination, length) =
                                (state.source, state.destination, state.length);
                            state.engine.start(source, destination, length);
                            if state.engine.status() == Status::Error {
                                state.set_irq(true);
                            }
                            self.wake = state.engine.status() == Status::Busy;
                        }
                        ACKNOWLEDGE => state.set_irq(false),
                        RESET => {
                            state.set_irq(false);
                            state.source = 0;
                            state.destination = 0;
                            state.length = 0;
                            state.range_index = 0;
                            state.engine.reset();
                            self.wake = state.engine.status() == Status::Busy;
                        }
                        _ => {
                            return TargetCompletion::Respond(ResponseResult::Fault(
                                Fault::InvalidMmioAccess,
                            ));
                        }
                    },
                    _ => unreachable!(),
                }
                ResponseResult::WriteAck
            }
            Operation::Read { .. } => {
                let value = match register {
                    Register::Source => state.source,
                    Register::Destination => state.destination,
                    Register::Length => state.length,
                    Register::Status => before as u64,
                    Register::Error => state.engine.error() as u64,
                    Register::RangeCount => state.engine.completed_ranges().count() as u64,
                    Register::RangeIndex => state.range_index as u64,
                    Register::RangeOffset | Register::RangeLength => state
                        .engine
                        .completed_ranges()
                        .nth(state.range_index)
                        .map_or(0, |span| {
                            if matches!(register, Register::RangeOffset) {
                                span.start
                            } else {
                                span.end - span.start
                            }
                        }),
                    Register::Command => unreachable!(),
                };
                ResponseResult::ReadData(value.to_le_bytes().into())
            }
            _ => unreachable!(),
        };
        state.publish(before);
        TargetCompletion::Respond(response)
    }
}

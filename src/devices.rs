pub mod dma;
mod plic;
#[cfg(test)]
mod tests;
mod uart;
pub mod virtio;

use crate::{
    clock::Tick,
    console::Byte,
    memory::{Fault, FixedDevice, Operation, Request, ResponseResult, TargetCompletion},
    timer::{ClockConfig, Line},
};
use std::{
    cell::RefCell,
    io::Write,
    num::NonZeroU64,
    rc::Rc,
    sync::mpsc::{Receiver, TryRecvError},
};

struct Serial {
    rx: Receiver<u8>,
    tx: Box<dyn Write>,
    poll: Option<u64>,
    error: Option<std::io::Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Uart,
    Plic,
    Clint,
    Finisher,
}

pub(crate) struct Signals {
    uart: uart::Uart,
    plic: plic::Plic,
    uart_source: u32,
    msip: bool,
    levels: u64,
    poll_interval: u64,
    serial: Option<Serial>,
}

impl Signals {
    fn refresh(&mut self) {
        self.plic.input(self.uart_source, self.uart.cause() != 1);
        self.update_levels();
    }
    fn update_levels(&mut self) {
        self.levels = self.plic.interrupts() | (u64::from(self.msip) << 3);
    }
    pub(crate) fn interrupts(&mut self, at: u64) -> u64 {
        if let Some(serial) = &mut self.serial
            && serial.poll.is_some_and(|when| when <= at)
        {
            let delay = u128::from(self.poll_interval).min(self.uart.frame_ticks());
            serial.poll = (u128::from(at) + delay).try_into().ok();
            let slots = self.uart.receive_slots();
            if slots != 0 {
                match serial.rx.try_recv() {
                    Ok(first) => self.uart.enqueue_input(
                        at,
                        std::iter::once(first).chain(serial.rx.try_iter().take(slots - 1)),
                    ),
                    Err(TryRecvError::Disconnected) => serial.poll = None,
                    Err(TryRecvError::Empty) => (),
                }
            }
        }
        if self.uart.next_change().is_some_and(|next| next <= at) {
            let first = self.uart.output.len();
            self.uart.advance(at);
            if let Some(serial) = &mut self.serial
                && serial.error.is_none()
                && first < self.uart.output.len()
            {
                let mut sent = self.uart.output[first..].iter();
                serial.error = sent
                    .try_for_each(|byte| serial.tx.write_all(&[byte.value]))
                    .and_then(|()| serial.tx.flush())
                    .err();
            }
            self.refresh();
        }
        self.levels
    }
    pub(crate) fn next_change(&self) -> Option<u64> {
        self.uart
            .next_change()
            .into_iter()
            .chain(self.serial.as_ref().and_then(|serial| serial.poll))
            .min()
    }
}

pub(crate) struct PlicInput {
    signals: Rc<RefCell<Signals>>,
    source: u32,
}

impl PlicInput {
    pub(crate) fn set(&self, high: bool) {
        let mut signals = self.signals.borrow_mut();
        signals.plic.input(self.source, high);
        signals.update_levels();
    }
}

pub struct Platform {
    timer: Line,
    signals: Rc<RefCell<Signals>>,
}

impl Platform {
    pub fn new(
        clock: ClockConfig,
        uart_source: u32,
        sources: u32,
        ticks_per_second: NonZeroU64,
        uart_clock_hz: NonZeroU64,
        rx: Vec<u8>,
        rx_after_tx: Vec<u8>,
    ) -> Result<Self, String> {
        if !(1..=1023).contains(&sources) || !(1..=sources).contains(&uart_source) {
            return Err("PLIC requires 1..1023 sources and a connected UART source".into());
        }
        let ClockConfig::Simulated { .. } = clock else {
            return Err("CLINT requires a simulated timebase".into());
        };
        let uart = uart::Uart::new(ticks_per_second, uart_clock_hz, rx, rx_after_tx);
        uart.validate_deadlines()?;
        let signals = Rc::new(RefCell::new(Signals {
            uart,
            plic: plic::Plic::new(sources),
            uart_source,
            msip: false,
            levels: 0,
            poll_interval: ticks_per_second.get().div_ceil(1000),
            serial: None,
        }));
        let mut timer = clock.build();
        timer.devices = Some(signals.clone());
        Ok(Self {
            timer: Rc::new(RefCell::new(timer)),
            signals,
        })
    }
    pub(crate) fn plic_input(&self, source: u32) -> PlicInput {
        PlicInput {
            signals: self.signals.clone(),
            source,
        }
    }

    pub fn timer(&self) -> Line {
        self.timer.clone()
    }

    pub fn attach_serial(&self, rx: Receiver<u8>, tx: Box<dyn Write>) {
        self.signals.borrow_mut().serial = Some(Serial {
            rx,
            tx,
            poll: Some(0),
            error: None,
        });
    }
    pub fn target<'a>(
        &self,
        kind: Kind,
        latency: NonZeroU64,
        output: &'a RefCell<Vec<Byte>>,
    ) -> Mmio<'a> {
        Mmio {
            kind,
            latency,
            timer: self.timer(),
            signals: self.signals.clone(),
            output,
        }
    }
    pub fn flush_console(&self, at: u64, output: &RefCell<Vec<Byte>>) -> Result<(), String> {
        let mut signals = self.signals.borrow_mut();
        signals.interrupts(at);
        output.borrow_mut().append(&mut signals.uart.output);
        if let Some(error) = signals
            .serial
            .as_mut()
            .and_then(|serial| serial.error.take())
        {
            return Err(format!("serial output failed: {error}"));
        }
        signals.uart.validate_deadlines()
    }
}

pub struct Mmio<'a> {
    kind: Kind,
    latency: NonZeroU64,
    timer: Line,
    signals: Rc<RefCell<Signals>>,
    output: &'a RefCell<Vec<Byte>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct PlatformState(Registers);

#[derive(serde::Serialize, serde::Deserialize)]
enum Registers {
    Uart(uart::Uart, Vec<Byte>),
    Plic(plic::Plic),
    Clint {
        compare: u64,
        offset: u64,
        msip: bool,
    },
    Finisher,
}

impl FixedDevice for Mmio<'_> {
    fn save_device(&self) -> Result<crate::memory::DeviceState, String> {
        let signals = self.signals.borrow();
        if signals.serial.is_some() {
            return Err("live serial input cannot be checkpointed".into());
        }
        let regs = match self.kind {
            Kind::Uart => {
                signals.uart.validate_deadlines()?;
                Registers::Uart(signals.uart.clone(), self.output.borrow().clone())
            }
            Kind::Plic => Registers::Plic(signals.plic.clone()),
            Kind::Clint => {
                let timer = self.timer.borrow();
                Registers::Clint {
                    compare: timer.compare,
                    offset: timer.offset,
                    msip: signals.msip,
                }
            }
            Kind::Finisher => Registers::Finisher,
        };
        Ok(crate::memory::DeviceState::Platform(Box::new(
            PlatformState(regs),
        )))
    }

    fn restore_device(&mut self, state: crate::memory::DeviceState) -> Result<(), String> {
        let crate::memory::DeviceState::Platform(state) = state else {
            return Err("expected platform checkpoint".into());
        };
        let mut signals = self.signals.borrow_mut();
        if signals.serial.is_some() {
            return Err("cannot restore into live serial".into());
        }
        match (self.kind, state.0) {
            (Kind::Uart, Registers::Uart(uart, output)) => {
                signals.uart.restore(uart)?;
                self.output.replace(output);
            }
            (Kind::Plic, Registers::Plic(plic)) => signals.plic.restore(plic)?,
            (
                Kind::Clint,
                Registers::Clint {
                    compare,
                    offset,
                    msip,
                },
            ) => {
                let mut timer = self.timer.borrow_mut();
                timer.compare = compare;
                timer.offset = offset;
                signals.msip = msip;
            }
            (Kind::Finisher, Registers::Finisher) => (),
            _ => return Err("platform checkpoint device mismatch".into()),
        }
        signals.update_levels();
        Ok(())
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        let size = match &request.operation {
            Operation::Read { size } => *size,
            Operation::Write { data } => data.len(),
            _ => return Err(Fault::InvalidMmioAccess),
        };
        let valid = match self.kind {
            Kind::Uart => size == 1 && offset < 8,
            Kind::Plic => size == 4 && offset.is_multiple_of(4),
            Kind::Clint => matches!(
                (offset, size),
                (0, 4) | (0x4000 | 0xbff8, 4 | 8) | (0x4004 | 0xbffc, 4)
            ),
            Kind::Finisher => offset == 0 && size == 4,
        };
        if valid {
            Ok(0)
        } else {
            Err(Fault::InvalidMmioAccess)
        }
    }
    fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
        self.latency
    }
    fn complete(&mut self, at: Tick, offset: usize, request: &Request) -> TargetCompletion {
        let at = at.0;
        let (size, write) = match &request.operation {
            Operation::Read { size } => (*size, None),
            Operation::Write { data } => {
                let mut value = [0; 8];
                value[..data.len()].copy_from_slice(data);
                (data.len(), Some(u64::from_le_bytes(value)))
            }
            _ => unreachable!(),
        };
        let mut signals = self.signals.borrow_mut();
        signals.interrupts(at);
        let value = match self.kind {
            Kind::Uart => u64::from(signals.uart.access(at, offset, write.map(|v| v as u8))),
            Kind::Plic => u64::from(signals.plic.access(offset, write.map(|v| v as u32))),
            Kind::Clint if offset == 0 => {
                if let Some(value) = write {
                    signals.msip = value & 1 != 0;
                }
                u64::from(signals.msip)
            }
            Kind::Clint => {
                let mut timer = self.timer.borrow_mut();
                let is_time = offset >= 0xbff8;
                let old = if is_time {
                    timer.time(at)
                } else {
                    timer.compare
                };
                let shift = (offset & 4) * 8;
                if let Some(value) = write {
                    let mask = if size == 8 {
                        u64::MAX
                    } else {
                        u64::from(u32::MAX) << shift
                    };
                    let new = (old & !mask) | ((value << shift) & mask);
                    if is_time {
                        timer.set_time(at, new);
                    } else {
                        timer.compare = new;
                    }
                }
                old >> shift
            }
            Kind::Finisher => {
                self.output.borrow_mut().append(&mut signals.uart.output);
                match write.map(|v| v & 0xffff) {
                    Some(0x5555) => return TargetCompletion::Exit(0),
                    Some(0x3333) => return TargetCompletion::Exit((write.unwrap() >> 16).max(1)),
                    _ => 0,
                }
            }
        };
        signals.refresh();
        self.output.borrow_mut().append(&mut signals.uart.output);
        TargetCompletion::Respond(if write.is_some() {
            ResponseResult::WriteAck
        } else {
            ResponseResult::ReadData((&value.to_le_bytes()[..size]).into())
        })
    }
}

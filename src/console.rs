//! Output-only SimpleUart target. Host display is outside the simulated device.
use crate::clock::Tick;
use crate::memory::{Fault, FixedDevice, Operation, Request, ResponseResult, TargetCompletion};
use std::{cell::RefCell, num::NonZeroU64};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Byte {
    pub at: u64,
    pub value: u8,
}

pub struct SimpleUart<'a> {
    pub latency: NonZeroU64,
    pub output: &'a RefCell<Vec<Byte>>,
}

impl FixedDevice for SimpleUart<'_> {
    fn save_device(&self) -> Result<crate::memory::DeviceState, String> {
        Ok(crate::memory::DeviceState::Console(
            self.output.borrow().clone(),
        ))
    }

    fn restore_device(&mut self, state: crate::memory::DeviceState) -> Result<(), String> {
        let crate::memory::DeviceState::Console(output) = state else {
            return Err("expected console checkpoint".into());
        };
        self.output.replace(output);
        Ok(())
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        match &request.operation {
            Operation::Write { data } if offset == 0 && data.len() == 1 => Ok(0),
            _ => Err(Fault::InvalidMmioAccess),
        }
    }
    fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
        self.latency
    }
    fn on_accept(&mut self, at: Tick, _: usize, request: &Request) {
        let Operation::Write { data } = &request.operation else {
            unreachable!()
        };
        self.output.borrow_mut().push(Byte {
            at: at.0,
            value: data[0],
        });
    }
    fn complete(&mut self, _: Tick, _: usize, _: &Request) -> TargetCompletion {
        TargetCompletion::Respond(ResponseResult::WriteAck)
    }
}

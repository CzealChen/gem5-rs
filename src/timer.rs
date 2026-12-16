use crate::clock::Tick;
use crate::memory::{
    Fault, FixedDevice, InterruptWake, Operation, Request, ResponseResult, TargetCompletion,
};
use std::{
    cell::RefCell,
    num::NonZeroU64,
    rc::Rc,
    time::{Duration, Instant},
};

pub type Line = Rc<RefCell<Timer>>;

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClockConfig {
    Simulated { tick_period: NonZeroU64 },
    Wall { frequency_hz: NonZeroU64 },
}

impl ClockConfig {
    pub fn build(self) -> Timer {
        match self {
            Self::Simulated { tick_period } => Timer::new(tick_period),
            Self::Wall { frequency_hz } => Timer {
                clock: Clock::Wall {
                    frequency_hz,
                    start: Instant::now(),
                },
                compare: u64::MAX,
                offset: 0,
                devices: None,
            },
        }
    }
}

enum Clock {
    Simulated(NonZeroU64),
    Wall {
        frequency_hz: NonZeroU64,
        start: Instant,
    },
}

fn wall_count(elapsed: Duration, frequency_hz: NonZeroU64) -> u64 {
    let frequency = frequency_hz.get();
    let whole = elapsed.as_secs().wrapping_mul(frequency);
    let fraction = u128::from(elapsed.subsec_nanos()) * u128::from(frequency) / 1_000_000_000;
    whole.wrapping_add(fraction as u64)
}

pub struct Timer {
    clock: Clock,
    pub(crate) compare: u64,
    pub(crate) offset: u64,
    pub(crate) devices: Option<Rc<RefCell<crate::devices::Signals>>>,
}

impl Timer {
    pub fn new(tick_period: NonZeroU64) -> Self {
        Self {
            clock: Clock::Simulated(tick_period),
            compare: u64::MAX,
            offset: 0,
            devices: None,
        }
    }
    fn validate_checkpoint(&self) -> Result<(), String> {
        if !self.simulated() || self.devices.is_some() {
            return Err("checkpoint requires a standalone simulated timer".into());
        }
        Ok(())
    }

    pub fn reset_wall_clock(&mut self) {
        if let Clock::Wall { start, .. } = &mut self.clock {
            *start = Instant::now();
        }
    }
    pub fn time(&self, at: u64) -> u64 {
        self.offset.wrapping_add(match self.clock {
            Clock::Simulated(period) => at / period,
            Clock::Wall {
                frequency_hz,
                start,
            } => wall_count(start.elapsed(), frequency_hz),
        })
    }
    pub(crate) fn set_time(&mut self, at: u64, new: u64) {
        self.offset = self.offset.wrapping_add(new.wrapping_sub(self.time(at)));
    }
    pub fn pending(&self, at: u64) -> bool {
        self.time(at) >= self.compare
    }
    pub fn interrupts(&self, at: u64) -> u64 {
        (u64::from(self.pending(at)) << 7)
            | self
                .devices
                .as_ref()
                .map_or(0, |s| s.borrow_mut().interrupts(at))
    }
    pub(crate) fn simulated(&self) -> bool {
        matches!(self.clock, Clock::Simulated(_))
    }
    pub(crate) fn next_event(&self, at: u64, timer_enabled: bool) -> Option<InterruptWake> {
        let timer = match self.clock {
            Clock::Simulated(period) if timer_enabled && self.time(at) < self.compare => {
                let deadline = (at / period)
                    .checked_add(self.compare - self.time(at))
                    .and_then(|t| t.checked_mul(period.get()));
                Some(deadline.map_or(InterruptWake::Overflow, |t| InterruptWake::At(Tick(t))))
            }
            _ => None,
        };
        let device = self.devices.as_ref().and_then(|s| s.borrow().next_change());
        timer
            .into_iter()
            .chain(device.map(|t| InterruptWake::At(Tick(t))))
            .min()
    }
}

pub struct Mmio {
    pub timer: Line,
    pub latency: NonZeroU64,
}

impl FixedDevice for Mmio {
    fn save_device(&self) -> Result<crate::memory::DeviceState, String> {
        let timer = self.timer.borrow();
        timer.validate_checkpoint()?;
        Ok(crate::memory::DeviceState::Timer {
            compare: timer.compare,
            offset: timer.offset,
        })
    }

    fn restore_device(&mut self, state: crate::memory::DeviceState) -> Result<(), String> {
        let crate::memory::DeviceState::Timer { compare, offset } = state else {
            return Err("expected timer checkpoint".into());
        };
        let mut timer = self.timer.borrow_mut();
        timer.validate_checkpoint()?;
        timer.compare = compare;
        timer.offset = offset;
        Ok(())
    }

    fn select_lane(&self, offset: usize, request: &Request) -> Result<usize, Fault> {
        match &request.operation {
            Operation::Read { size: 8 } if matches!(offset, 0 | 8) => Ok(0),
            Operation::Write { data } if offset == 8 && data.len() == 8 => Ok(0),
            _ => Err(Fault::InvalidMmioAccess),
        }
    }
    fn service_latency(&self, _: Tick, _: usize, _: &Request) -> NonZeroU64 {
        self.latency
    }
    fn complete(&mut self, at: Tick, offset: usize, request: &Request) -> TargetCompletion {
        let at = at.0;
        let mut timer = self.timer.borrow_mut();
        TargetCompletion::Respond(match &request.operation {
            Operation::Read { .. } => ResponseResult::ReadData(
                (if offset == 0 {
                    timer.time(at)
                } else {
                    timer.compare
                })
                .to_le_bytes()
                .into(),
            ),
            Operation::Write { data } => {
                timer.compare =
                    u64::from_le_bytes(data.as_slice().try_into().expect("validated width"));
                ResponseResult::WriteAck
            }
            _ => unreachable!("validated access"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(operation: Operation) -> Request {
        Request {
            source: 0,
            initiator: Some(0),
            id: 0,
            address: crate::address::PhysicalAddress(0),
            operation,
            priority: 0,
        }
    }

    #[test]
    fn mmio_clock_deadline_rearm_and_access_widths() {
        let line = Rc::new(RefCell::new(Timer::new(NonZeroU64::new(10).unwrap())));
        let mut mmio = Mmio {
            timer: line.clone(),
            latency: NonZeroU64::new(3).unwrap(),
        };
        let read = request(Operation::Read { size: 8 });
        assert!(!line.borrow().pending(100));
        let TargetCompletion::Respond(ResponseResult::ReadData(bytes)) =
            mmio.complete(Tick(129), 0, &read)
        else {
            panic!("read mtime");
        };
        assert_eq!(u64::from_le_bytes(bytes.as_slice().try_into().unwrap()), 12);
        let write = request(Operation::Write {
            data: 15_u64.to_le_bytes().to_vec(),
        });
        assert_eq!(mmio.select_lane(8, &write), Ok(0));
        assert_eq!(mmio.select_lane(0, &write), Err(Fault::InvalidMmioAccess));
        mmio.complete(Tick(130), 8, &write);
        assert!(!line.borrow().pending(149));
        assert!(line.borrow().pending(150));
        mmio.complete(
            Tick(160),
            8,
            &request(Operation::Write {
                data: 100_u64.to_le_bytes().to_vec(),
            }),
        );
        assert!(!line.borrow().pending(160));
        for op in [
            Operation::Fetch { size: 8 },
            Operation::Read { size: 4 },
            Operation::Write { data: vec![0; 4] },
        ] {
            assert_eq!(
                mmio.select_lane(8, &request(op)),
                Err(Fault::InvalidMmioAccess)
            );
        }
        assert_eq!(mmio.select_lane(1, &read), Err(Fault::InvalidMmioAccess));
    }

    #[test]
    fn timer_checkpoint_restores_compare_and_offset_on_the_shared_line() {
        let line = Rc::new(RefCell::new(Timer::new(NonZeroU64::MIN)));
        let mut mmio = Mmio {
            timer: line.clone(),
            latency: NonZeroU64::MIN,
        };
        line.borrow_mut().set_time(10, 100);
        line.borrow_mut().compare = 120;
        let saved = mmio.save_device().unwrap();
        line.borrow_mut().set_time(10, 0);
        line.borrow_mut().compare = 0;
        mmio.restore_device(saved).unwrap();
        assert!(!line.borrow().pending(29));
        assert!(line.borrow().pending(30));
        *line.borrow_mut() = ClockConfig::Wall {
            frequency_hz: NonZeroU64::MIN,
        }
        .build();
        assert!(mmio.save_device().is_err());
    }

    #[test]
    fn clock_config_rejects_zero_before_construction_and_round_trips_valid_clocks() {
        for (kind, field) in [("simulated", "tick_period"), ("wall", "frequency_hz")] {
            let invalid = serde_json::json!({"kind": kind, (field): 0});
            assert!(
                serde_json::from_value::<ClockConfig>(invalid).is_err(),
                "{kind}"
            );
            for value in [1, u64::MAX] {
                let encoded = serde_json::json!({"kind": kind, (field): value});
                let clock: ClockConfig = serde_json::from_value(encoded.clone()).unwrap();
                assert_eq!(serde_json::to_value(clock).unwrap(), encoded);
                assert_eq!(clock.build().simulated(), kind == "simulated");
            }
        }
    }

    #[test]
    fn wall_mtime_wraps_without_losing_the_subsecond_count() {
        let frequency = NonZeroU64::new(1 << 63).unwrap();
        assert_eq!(wall_count(Duration::from_secs(2), frequency), 0);
        assert_eq!(wall_count(Duration::from_millis(2500), frequency), 1 << 62);
        assert_eq!(
            wall_count(Duration::from_secs(u64::MAX), NonZeroU64::MAX),
            1
        );
        assert_eq!(
            wall_count(Duration::from_millis(1500), NonZeroU64::MAX),
            (1 << 63) - 2
        );
    }

    #[test]
    fn wall_frequency_uses_monotonic_elapsed_time_not_simulation_ticks() {
        assert_eq!(
            wall_count(
                Duration::from_micros(1234),
                NonZeroU64::new(1_000_000).unwrap()
            ),
            1234
        );
        assert_eq!(
            wall_count(
                Duration::from_nanos(999),
                NonZeroU64::new(1_000_000).unwrap()
            ),
            0
        );
        let timer = ClockConfig::Wall {
            frequency_hz: NonZeroU64::new(1_000_000).unwrap(),
        }
        .build();
        let before = timer.time(u64::MAX);
        std::thread::sleep(Duration::from_millis(2));
        assert!(timer.time(0) >= before + 1000);
    }
}

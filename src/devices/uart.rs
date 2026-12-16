use crate::console::Byte;
use std::{collections::VecDeque, num::NonZeroU64};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Uart {
    ier: u8,
    lcr: u8,
    mcr: u8,
    modem_delta: u8,
    scratch: u8,
    divisor: [u8; 2],
    fifo: u8,
    rx: VecDeque<u8>,
    tx: VecDeque<u8>,
    shift: Option<(u128, u8)>,
    incoming: Option<u128>,
    timeout: Option<u128>,
    timed_out: bool,
    ticks_per_second: NonZeroU64,
    clock_hz: NonZeroU64,
    thre: bool,
    overrun: bool,
    host: VecDeque<u8>,
    prompt: Vec<u8>,
    suffix: VecDeque<u8>,
    pub output: Vec<Byte>,
}

impl Uart {
    pub(super) fn restore(&mut self, saved: Self) -> Result<(), String> {
        if saved.ticks_per_second != self.ticks_per_second
            || saved.clock_hz != self.clock_hz
            || saved.rx.len() > saved.capacity()
            || saved.tx.len() > saved.capacity()
            || saved.ier & !0x0f != 0
            || saved.mcr & !0x1f != 0
            || saved.modem_delta & !0x0f != 0
            || saved.fifo & !0xc1 != 0
        {
            return Err("invalid UART checkpoint".into());
        }
        saved.validate_deadlines()?;
        *self = saved;
        Ok(())
    }

    pub fn new(
        ticks_per_second: NonZeroU64,
        clock_hz: NonZeroU64,
        rx: Vec<u8>,
        prompt: Vec<u8>,
    ) -> Self {
        let mut uart = Self {
            ier: 0,
            lcr: 0,
            mcr: 0,
            modem_delta: 0,
            scratch: 0,
            divisor: [1, 0],
            fifo: 0,
            rx: VecDeque::new(),
            tx: VecDeque::new(),
            shift: None,
            incoming: None,
            timeout: None,
            timed_out: false,
            ticks_per_second,
            clock_hz,
            thre: false,
            overrun: false,
            host: rx.into(),
            prompt,
            suffix: VecDeque::new(),
            output: Vec::new(),
        };
        uart.schedule_input(0);
        uart
    }

    fn capacity(&self) -> usize {
        if self.fifo & 1 != 0 { 16 } else { 1 }
    }

    fn word_mask(&self) -> u8 {
        u8::MAX >> (3 - (self.lcr & 3))
    }

    pub(super) fn enqueue_input(&mut self, at: u64, bytes: impl Iterator<Item = u8>) {
        self.host.extend(bytes);
        self.schedule_input(at);
    }

    pub(super) fn receive_slots(&self) -> usize {
        self.capacity()
            .saturating_sub(self.rx.len() + self.host.len())
    }

    pub(super) fn frame_ticks(&self) -> u128 {
        let bits = 5 + (self.lcr & 3);
        let stop_halves = if self.lcr & 4 == 0 {
            2
        } else if bits == 5 {
            3
        } else {
            4
        };
        let halves = 2 * (1 + bits + u8::from(self.lcr & 8 != 0)) + stop_halves;
        let divisor = u16::from_le_bytes(self.divisor).max(1);
        let numerator =
            u128::from(self.ticks_per_second.get()) * u128::from(divisor) * 8 * u128::from(halves);
        numerator.div_ceil(u128::from(self.clock_hz.get()))
    }

    fn schedule_input(&mut self, at: u64) {
        if self.incoming.is_none()
            && self.prompt.is_empty()
            && self.mcr & 0x10 == 0
            && !self.host.is_empty()
            && self.rx.len() < self.capacity()
        {
            self.incoming = Some(u128::from(at) + self.frame_ticks());
        }
    }

    fn receive_activity(&mut self, at: u64) {
        self.timed_out = false;
        self.timeout = if self.fifo & 1 != 0 && !self.rx.is_empty() {
            Some(u128::from(at) + 4 * self.frame_ticks())
        } else {
            None
        };
    }

    fn receive(&mut self, at: u64, byte: u8) {
        if self.rx.len() < self.capacity() {
            self.rx.push_back(byte & self.word_mask());
        } else {
            self.overrun = true;
        }
        self.receive_activity(at);
    }

    fn load_shift(&mut self, at: u64) {
        if let Some(byte) = self.tx.pop_front() {
            self.shift = Some((u128::from(at) + self.frame_ticks(), byte & self.word_mask()));
            if self.tx.is_empty() {
                self.thre = true;
            }
        }
    }

    pub fn advance(&mut self, at: u64) {
        while let Some(next) = self.next_change().filter(|next| *next <= at) {
            let deadline = u128::from(next);
            if let Some((_, byte)) = self.shift.filter(|(tick, _)| *tick == deadline) {
                self.shift = None;
                if self.mcr & 0x10 != 0 {
                    self.receive(next, byte);
                } else {
                    self.output.push(Byte {
                        at: next,
                        value: byte,
                    });
                    if !self.prompt.is_empty() {
                        self.suffix.push_back(byte);
                        if self.suffix.len() > self.prompt.len() {
                            self.suffix.pop_front();
                        }
                        if self.suffix.iter().eq(&self.prompt) {
                            self.prompt.clear();
                            self.suffix.clear();
                            self.schedule_input(next);
                        }
                    }
                }
                self.load_shift(next);
            }
            if self.incoming == Some(deadline) {
                self.incoming = None;
                if self.mcr & 0x10 == 0
                    && let Some(byte) = self.host.pop_front()
                {
                    self.receive(next, byte);
                }
                self.schedule_input(next);
            }
            if self.timeout == Some(deadline) {
                self.timeout = None;
                self.timed_out = true;
            }
        }
    }

    fn deadlines(&self) -> impl Iterator<Item = u128> {
        [
            self.shift.map(|(tick, _)| tick),
            self.incoming,
            self.timeout,
        ]
        .into_iter()
        .flatten()
    }

    pub fn next_change(&self) -> Option<u64> {
        self.deadlines().min().and_then(|at| at.try_into().ok())
    }

    pub fn validate_deadlines(&self) -> Result<(), String> {
        if let Some(at) = self.deadlines().find(|&at| at > u128::from(u64::MAX)) {
            return Err(format!("UART event tick overflow: {at}"));
        }
        Ok(())
    }

    fn modem_status(&self) -> u8 {
        if self.mcr & 0x10 == 0 {
            0xb0
        } else {
            ((self.mcr & 1) << 5)
                | ((self.mcr & 2) << 3)
                | ((self.mcr & 4) << 4)
                | ((self.mcr & 8) << 4)
        }
    }

    pub fn cause(&self) -> u8 {
        let threshold = if self.fifo & 1 != 0 {
            [1, 4, 8, 14][usize::from(self.fifo >> 6)]
        } else {
            1
        };
        if self.ier & 4 != 0 && self.overrun {
            6
        } else if self.ier & 1 != 0 && self.rx.len() >= threshold {
            4
        } else if self.ier & 1 != 0 && self.timed_out {
            12
        } else if self.ier & 2 != 0 && self.thre {
            2
        } else if self.ier & 8 != 0 && self.modem_delta != 0 {
            0
        } else {
            1
        }
    }

    pub fn access(&mut self, at: u64, index: usize, write: Option<u8>) -> u8 {
        if self.lcr & 0x80 != 0 && index < 2 {
            if let Some(value) = write {
                self.divisor[index] = value;
            }
            return self.divisor[index];
        }
        if let Some(value) = write {
            match index {
                0 => {
                    self.thre = false;
                    if self.tx.len() < self.capacity() {
                        self.tx.push_back(value);
                    }
                    if self.shift.is_none() {
                        self.load_shift(at);
                    }
                }
                1 => {
                    if value & !self.ier & 2 != 0 && self.tx.is_empty() {
                        self.thre = true;
                    }
                    self.ier = value & 0x0f;
                }
                2 => {
                    let mode_change = (self.fifo ^ value) & 1 != 0;
                    self.fifo = value & 0xc1;
                    if mode_change || value & 2 != 0 {
                        self.rx.clear();
                        self.overrun = false;
                        self.receive_activity(at);
                        self.schedule_input(at);
                    }
                    if mode_change || value & 4 != 0 {
                        self.tx.clear();
                        self.thre = true;
                    }
                }
                3 => self.lcr = value,
                4 => {
                    let old = self.modem_status();
                    self.mcr = value & 0x1f;
                    let new = self.modem_status();
                    self.modem_delta |= ((old ^ new) >> 4) & 0x0f;
                    self.schedule_input(at);
                }
                7 => self.scratch = value,
                _ => (),
            }
            return 0;
        }
        match index {
            0 => {
                let byte = self.rx.pop_front().unwrap_or(0);
                self.receive_activity(at);
                self.schedule_input(at);
                byte
            }
            1 => self.ier,
            2 => {
                let cause = self.cause();
                if cause == 2 {
                    self.thre = false;
                }
                cause | if self.fifo & 1 != 0 { 0xc0 } else { 0 }
            }
            3 => self.lcr,
            4 => self.mcr,
            5 => {
                let status = u8::from(!self.rx.is_empty())
                    | (u8::from(self.overrun) << 1)
                    | (u8::from(self.tx.is_empty()) << 5)
                    | (u8::from(self.shift.is_none()) << 6);
                self.overrun = false;
                status
            }
            6 => self.modem_status() | std::mem::take(&mut self.modem_delta),
            7 => self.scratch,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_rejects_reserved_register_bits() {
        let new = || {
            Uart::new(
                NonZeroU64::MIN,
                NonZeroU64::new(256).unwrap(),
                vec![],
                vec![],
            )
        };
        let saved = serde_json::to_value(new()).unwrap();
        for (path, value) in [
            ("/ier", serde_json::json!(0x10)),
            ("/mcr", serde_json::json!(0x20)),
            ("/modem_delta", serde_json::json!(0x10)),
            ("/fifo", serde_json::json!(0x02)),
        ] {
            let mut altered = saved.clone();
            *altered.pointer_mut(path).unwrap() = value;
            let state: Uart = serde_json::from_value(altered).unwrap();
            assert!(new().restore(state).is_err(), "{path}");
        }
        let restore = new().restore(serde_json::from_value(saved).unwrap());
        assert!(restore.is_ok());
    }
}

//! Streaming architectural comparison against an isolated, versioned reference.
use crate::{
    elf,
    observation::{MemoryEffect, Observer, Retirement},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const SPIKE_COMMIT: &str = "d140cbc0ae4ef4fc64ad323f3f175ff15f6dca56";
pub const PROTOCOL_VERSION: u32 = include!("../tools/spike/protocol-version");
const MAX_MESSAGE: usize = 16384;

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub adapter: String,
    pub timeout_ms: u64,
    pub expected_exit_code: u64,
    pub expected_failure: bool,
    #[serde(default)]
    pub allow_instruction_limit: bool,
}

impl Config {
    pub fn validate(self) -> Result<Self, String> {
        if self.adapter.is_empty() {
            return Err("reference adapter path must not be empty".into());
        }
        if self.timeout_ms == 0 || self.timeout_ms > 60_000 {
            return Err("reference timeout must be in 1..=60000 ms".into());
        }
        Ok(self)
    }
}

/// One worker performs blocking pipe I/O; the simulation thread imposes a
/// deadline on the whole exchange, including a potentially blocked write.
pub struct Reference {
    child: Option<Child>,
    requests: Option<SyncSender<String>>,
    responses: Receiver<Result<String, String>>,
    worker: Option<JoinHandle<()>>,
    timeout: Duration,
}

impl Reference {
    pub fn start(config: &Config) -> Result<Self, String> {
        config.clone().validate()?;
        let mut command = Command::new(&config.adapter);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .arg(crate::riscv::isa::ISA)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("start reference: {e}"))?;
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (send, receive) = mpsc::sync_channel::<String>(1);
        let (replies, responses) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            while let Ok(request) = receive.recv() {
                let reply = (|| {
                    input
                        .write_all(request.as_bytes())
                        .map_err(|e| format!("reference write: {e}"))?;
                    input
                        .write_all(b"\n")
                        .and_then(|()| input.flush())
                        .map_err(|e| format!("reference flush: {e}"))?;
                    let mut bytes = Vec::new();
                    (&mut output)
                        .take((MAX_MESSAGE + 1) as u64)
                        .read_until(b'\n', &mut bytes)
                        .map_err(|e| format!("reference read: {e}"))?;
                    if bytes.is_empty() {
                        return Err("reference EOF before response".into());
                    }
                    if bytes.len() > MAX_MESSAGE || bytes.last() != Some(&b'\n') {
                        return Err("reference oversized or unterminated response".into());
                    }
                    String::from_utf8(bytes)
                        .map(|line| line.trim_end().to_owned())
                        .map_err(|_| "reference non-UTF8 response".into())
                })();
                let failed = reply.is_err();
                if replies.send(reply).is_err() || failed {
                    break;
                }
            }
        });
        let mut reference = Self {
            child: Some(child),
            requests: Some(send),
            responses,
            worker: Some(worker),
            timeout: Duration::from_millis(config.timeout_ms),
        };
        let hello = reference.exchange("hello".into())?;
        if hello != format!("hello {PROTOCOL_VERSION} {SPIKE_COMMIT} pc_gpr_mem_msu") {
            return Err(format!("reference handshake mismatch: {hello}"));
        }
        Ok(reference)
    }

    pub fn exchange(&mut self, request: String) -> Result<String, String> {
        if request.len() >= MAX_MESSAGE || request.contains(['\n', '\r']) {
            return Err("invalid reference request framing".into());
        }
        self.requests
            .as_ref()
            .ok_or("reference already closed")?
            .send(request)
            .map_err(|_| "reference worker stopped".to_string())?;
        let reply = self
            .responses
            .recv_timeout(self.timeout)
            .map_err(|e| format!("reference response timeout/disconnect: {e}"))
            .and_then(|reply| reply);
        let reply = reply.map_err(|error| self.abort(error))?;
        if reply.starts_with("error ") {
            return Err(format!("reference rejected request: {reply}"));
        }
        Ok(reply)
    }

    fn ok(&mut self, request: String) -> Result<(), String> {
        let reply = self.exchange(request)?;
        if reply != "ok" {
            return Err(format!("reference expected ok, received {reply}"));
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Result<(), String> {
        let reply = self.exchange("quit".into())?;
        if reply != "bye" {
            return Err(format!("reference expected bye, received {reply}"));
        }
        self.requests.take();
        let start = Instant::now();
        loop {
            if let Some(status) = self
                .child
                .as_mut()
                .ok_or("reference already closed")?
                .try_wait()
                .map_err(|e| format!("reference wait: {e}"))?
            {
                self.child.take();
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("reference abnormal exit: {status}"))
                };
            }
            if start.elapsed() >= self.timeout {
                return Err(self.abort("reference shutdown timeout".into()));
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn abort(&mut self, reason: String) -> String {
        match self.terminate() {
            Ok(()) => reason,
            Err(error) => format!("{reason}, reference cleanup failed: {error}"),
        }
    }

    fn terminate(&mut self) -> std::io::Result<()> {
        self.requests.take();
        let worker = self.worker.take();
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            {
                use rustix::process::{Pid, Signal, kill_process_group};
                if let Err(error) = kill_process_group(Pid::from_child(&child), Signal::KILL) {
                    child.kill()?;
                    child.wait()?;
                    return Err(error.into());
                }
            }
            #[cfg(not(unix))]
            child.kill()?;
            child.wait()?;
        }
        if let Some(worker) = worker {
            worker
                .join()
                .map_err(|_| std::io::Error::other("reference worker panicked"))?;
        }
        Ok(())
    }
}

impl Drop for Reference {
    fn drop(&mut self) {
        if let Err(error) = self.terminate() {
            eprintln!("reference cleanup failed: {error}");
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Statistics {
    pub protocol_version: u32,
    pub reference_commit: String,
    pub compared: u64,
    pub synced_m5: u64,
    pub synced_console: u64,
    pub synced_exit: u64,
    pub passed: bool,
    pub synced_mmio: u64,
    pub traps: u64,
    pub interrupts: u64,
    pub csr_compared: u64,
    pub bounded: bool,
}

#[derive(Default)]
pub struct Platform {
    pub console: Vec<u64>,
    pub exit: Vec<(u64, usize)>,
    /// Board-validated timer: 64-bit reads at base/+8, writes only at +8.
    pub timers: Vec<u64>,
    pub machine_mode: bool,
    pub sv39: bool,
}

pub struct Driver {
    reference: Reference,
    config: Config,
    platform: Platform,
    reference_pc: u64,
    stats: Statistics,
    recent: VecDeque<String>,
    failure: Option<String>,
    interrupt_lines: u64,
}

fn state_command(command: &str, pc: u64, registers: &[u64; 32]) -> String {
    let mut text = format!("{command} {pc}");
    for reg in registers {
        text.push_str(&format!(" {reg}"));
    }
    text
}

impl Driver {
    pub fn start(
        config: Config,
        ram: std::ops::Range<u64>,
        image: &elf::Image,
        platform: Platform,
    ) -> Result<Self, String> {
        if ram.end <= ram.start {
            return Err("reference RAM range must be nonempty".into());
        }
        let mut reference = Reference::start(&config)?;
        let isa = crate::riscv::isa::ISA;
        let profile = if platform.sv39 {
            "sv39"
        } else if platform.machine_mode {
            "msu"
        } else {
            "bare"
        };
        let command = format!("init {isa} {profile} {} {}", ram.start, ram.end - ram.start);
        reference.ok(state_command(
            &command,
            image.entry,
            &image.initial_registers(),
        ))?;
        for segment in &image.segments {
            for (index, bytes) in segment.data.chunks(4096).enumerate() {
                use std::fmt::Write as _;
                let mut command = format!("load {} ", segment.address + (index * 4096) as u64);
                for byte in bytes {
                    write!(command, "{byte:02x}").unwrap();
                }
                reference.ok(command)?;
            }
        }
        Ok(Self {
            reference,
            config,
            platform,
            reference_pc: image.entry,
            stats: Statistics {
                protocol_version: PROTOCOL_VERSION,
                reference_commit: SPIKE_COMMIT.into(),
                ..Statistics::default()
            },
            recent: VecDeque::new(),
            failure: None,
            interrupt_lines: 0,
        })
    }

    fn ensure_active(&self) -> Result<(), String> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        if self.stats.passed {
            return Err("difftest already finished".into());
        }
        Ok(())
    }

    fn record_failure(&mut self, reason: String) -> &str {
        self.failure.get_or_insert(reason)
    }

    fn reject<T>(&mut self, reason: String) -> Result<T, String> {
        Err(self.record_failure(reason).to_owned())
    }

    fn complete(&mut self, bounded: bool) -> Result<Statistics, String> {
        if let Err(error) = self.reference.finish() {
            return self.reject(error);
        }
        self.stats.passed = true;
        self.stats.bounded = bounded;
        Ok(self.stats.clone())
    }

    pub fn finish(&mut self, exit: Option<crate::experiment::Exit>) -> Result<Statistics, String> {
        self.ensure_active()?;
        let expected = crate::experiment::Exit {
            code: self.config.expected_exit_code,
            failed: self.config.expected_failure,
        };
        if exit != Some(expected) {
            return self.reject(format!("difftest expected exit {expected:?}, got {exit:?}"));
        }
        self.complete(false)
    }

    pub fn finish_instruction_limit(&mut self) -> Result<Statistics, String> {
        self.ensure_active()?;
        if !self.config.allow_instruction_limit {
            return self.reject("difftest instruction-limit completion was not enabled".into());
        }
        self.complete(true)
    }

    fn check_machine(
        &mut self,
        dut: Option<crate::machine::Snapshot>,
        reference: Option<crate::machine::Snapshot>,
    ) -> Result<(), String> {
        if dut.is_some() != self.platform.machine_mode || dut != reference {
            return Err(format!(
                "machine CSR state DUT={dut:?}, reference={reference:?}"
            ));
        }
        if dut.is_some() {
            self.stats.csr_compared += 1;
        }
        Ok(())
    }

    fn inspect_machine(
        &mut self,
        pc: u64,
        registers: &[u64; 32],
        machine: crate::machine::Snapshot,
    ) -> Result<(), String> {
        let reply = self.reference.exchange("machine".into())?;
        let mut fields = reply.split_whitespace();
        if fields.next() != Some("machine") {
            return Err(format!("expected machine state: {reply}"));
        }
        if number(&mut fields)? != pc {
            return Err(format!("trap/platform next-PC differs: {reply}"));
        }
        for (index, expected) in registers.iter().enumerate() {
            if number(&mut fields)? != *expected {
                return Err(format!("trap/platform x{index} differs: {reply}"));
            }
        }
        let reference = parse_machine(&mut fields)?;
        if fields.next().is_some() {
            return Err("extra machine state fields".into());
        }
        self.check_machine(Some(machine), Some(reference))
    }

    fn compare(&mut self, commit: &Retirement) -> Result<(), String> {
        if commit.pc != self.reference_pc {
            return Err(format!(
                "pre-PC DUT={:#x}, reference={:#x}",
                commit.pc, self.reference_pc
            ));
        }
        if commit.machine.is_some() != self.platform.machine_mode {
            return Err("machine observation/configuration mismatch".into());
        }
        if let Some(service) = commit.service {
            if crate::m5::Operation::decode(commit.instruction) != Some(service)
                || commit.memory.is_some()
            {
                return Err("invalid completed service observation".into());
            }
            let instruction = self.reference.exchange("inspect".into())?;
            if instruction != format!("instruction {} {}", commit.pc, commit.instruction) {
                return Err(format!("platform instruction mismatch: {instruction}"));
            }
            if commit.next_pc != commit.pc.wrapping_add(4) {
                return Err("platform operation has nonsequential next PC".into());
            }
            let reply = self
                .reference
                .exchange(format!("service {}", commit.registers[crate::m5::RESULT]))?;
            let mut fields = reply.split_whitespace();
            if fields.next() != Some("service") || number(&mut fields)? != commit.next_pc {
                return Err(format!("invalid service state: {reply}"));
            }
            for (index, expected) in commit.registers.iter().enumerate() {
                let actual = number(&mut fields)?;
                if actual != *expected {
                    return Err(format!(
                        "service x{index} DUT={expected:#x}, reference={actual:#x}"
                    ));
                }
            }
            if fields.next().is_some() {
                return Err("extra service state fields".into());
            }
            if let Some(machine) = commit.machine {
                self.inspect_machine(commit.next_pc, &commit.registers, machine)?;
            }
            self.stats.synced_m5 += 1;
        } else {
            let device = commit.memory.as_ref().filter(|access| {
                let address = access.physical_address;
                if access.data.len() == 8
                    && self
                        .platform
                        .timers
                        .iter()
                        .any(|base| address == base + 8 || (!access.write && address == *base))
                {
                    self.stats.synced_mmio += 1;
                } else if access.write
                    && access.data.len() == 1
                    && self.platform.console.contains(&address)
                {
                    self.stats.synced_console += 1;
                } else if access.write && self.platform.exit.contains(&(address, access.data.len()))
                {
                    self.stats.synced_exit += 1;
                } else {
                    return false;
                }
                true
            });
            let command = if let Some(access) = device {
                let mut bytes = [0; 8];
                bytes[..access.data.len()].copy_from_slice(&access.data);
                if access.write {
                    format!(
                        "step-io {} write {}",
                        access.physical_address,
                        access.data.len()
                    )
                } else {
                    format!(
                        "step-io {} read {} {}",
                        access.physical_address,
                        access.data.len(),
                        u64::from_le_bytes(bytes)
                    )
                }
            } else if let Some(clock) = commit.clock {
                format!(
                    "step-clock {} {} {}",
                    clock.execute_cycle, clock.execute_time, clock.commit_cycle
                )
            } else {
                "step".into()
            };
            let reply = self.reference.exchange(command)?;
            if reply.starts_with("fault ") {
                return Err(format!("reference architectural {reply}"));
            }
            let state = parse_state(&reply)?;
            if (state.pc, state.instruction) != (commit.pc, commit.instruction) {
                return Err(format!(
                    "instruction DUT={:#x}/{:#x}, reference={:#x}/{:#x}",
                    commit.pc, commit.instruction, state.pc, state.instruction
                ));
            }
            if state.next_pc != commit.next_pc {
                return Err(format!(
                    "next-PC DUT={:#x}, reference={:#x}",
                    commit.next_pc, state.next_pc
                ));
            }
            for (index, (&dut, &reference)) in
                commit.registers.iter().zip(&state.registers).enumerate()
            {
                if dut != reference {
                    return Err(format!("x{index} DUT={dut:#x}, reference={reference:#x}"));
                }
            }
            if state.memory != commit.memory {
                return Err(format!(
                    "memory DUT={:?}, reference={:?}",
                    commit.memory, state.memory
                ));
            }
            self.check_machine(commit.machine, state.machine)?;
            self.stats.compared += u64::from(device.is_none());
        }
        self.reference_pc = commit.next_pc;
        Ok(())
    }
}

impl Observer for Driver {
    fn interrupt_lines(&mut self, levels: u64) -> Result<(), String> {
        self.ensure_active()?;
        if !self.platform.machine_mode {
            return self.reject("interrupt input requires machine mode".into());
        }
        if levels != self.interrupt_lines {
            if let Err(error) = self.reference.ok(format!("interrupts {levels}")) {
                return self.reject(error);
            }
            self.interrupt_lines = levels;
        }
        Ok(())
    }

    fn trapped(&mut self, trap: &crate::observation::Trap) -> Result<(), String> {
        self.ensure_active()?;
        let result = (|| {
            if !self.platform.machine_mode || trap.pc != self.reference_pc {
                return Err("trap pre-PC/configuration mismatch".to_string());
            }
            let reply = self.reference.exchange("step".into())?;
            let mut fields = reply.split_whitespace();
            if fields.next() != Some("fault") {
                return Err(format!("expected trap, reference {reply}"));
            }
            let pc = number(&mut fields)?;
            let _instruction = number(&mut fields)?;
            let cause = number(&mut fields)?;
            let epc = number(&mut fields)?;
            let value = number(&mut fields)?;
            let expected = if trap.machine.privilege == crate::machine::Privilege::Supervisor as u64
            {
                (trap.machine.scause, trap.machine.sepc, trap.machine.stval)
            } else {
                (trap.machine.mcause, trap.machine.mepc, trap.machine.mtval)
            };
            if fields.next().is_some() || pc != trap.pc || (cause, epc, value) != expected {
                return Err(format!("trap differs: DUT={trap:?}, reference={reply}"));
            }
            self.inspect_machine(trap.next_pc, &trap.registers, trap.machine)?;
            self.reference_pc = trap.next_pc;
            if cause >> 63 != 0 {
                self.stats.interrupts += 1;
            } else {
                self.stats.traps += 1;
            }
            Ok(())
        })();
        if let Err(error) = result {
            let error = format!(
                "difftest first trap difference at {:#x}: {error}; recent: {:?}",
                trap.pc, self.recent
            );
            return self.reject(error);
        }
        Ok(())
    }

    fn faulted(&mut self, fault: &crate::riscv::Fault) -> Result<(), String> {
        self.ensure_active()?;
        use crate::riscv::FaultReason;
        let Some((cause, value)) = fault.exception(crate::machine::Privilege::Machine) else {
            return self.reject("DUT memory protocol error is not an architectural trap".into());
        };
        let result = (|| {
            if fault.pc != self.reference_pc {
                return Err("fault pre-PC differs".to_string());
            }
            let response = self.reference.exchange("step".into())?;
            let fields: Vec<_> = response.split_whitespace().collect();
            if fields.len() != 6 || fields[0] != "fault" {
                return Err(format!("DUT fault {fault:?}, reference {response}"));
            }
            let values = fields[1..]
                .iter()
                .map(|v| {
                    v.parse::<u64>()
                        .map_err(|_| "invalid reference fault field".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            if values[0] != fault.pc
                || values[2] != cause
                || values[3] != fault.pc
                || values[4] != value
                || matches!(fault.reason, FaultReason::IllegalInstruction(word) if u64::from(word) != values[1])
            {
                return Err(format!("DUT fault {fault:?}, reference {response}"));
            }
            Ok(())
        })();
        if let Err(error) = result {
            let error = format!(
                "difftest first fault difference at pc {:#x}: {error}",
                fault.pc
            );
            return self.reject(error);
        }
        self.record_failure(format!(
            "DUT architectural fault matched reference: {fault:?}"
        ));
        Ok(())
    }

    fn retired(&mut self, retirement: &Retirement) -> Result<(), String> {
        self.ensure_active()?;
        if let Err(error) = self.compare(retirement) {
            let error = format!(
                "difftest first difference at pc {:#x}: {error}; recent: {:?}",
                retirement.pc, self.recent
            );
            return self.reject(error);
        }
        if self.recent.len() == 16 {
            self.recent.pop_front();
        }
        self.recent.push_back(format!(
            "{:#x}:{:08x}",
            retirement.pc, retirement.instruction
        ));
        Ok(())
    }
}

fn number(fields: &mut std::str::SplitWhitespace<'_>) -> Result<u64, String> {
    fields
        .next()
        .ok_or("reference missing state field")?
        .parse()
        .map_err(|_| "reference invalid integer".into())
}

fn parse_state(reply: &str) -> Result<Retirement, String> {
    let mut fields = reply.split_whitespace();
    if fields.next() != Some("state") {
        return Err(format!("reference expected state, received {reply}"));
    }
    let pc = number(&mut fields)?;
    let instruction =
        u32::try_from(number(&mut fields)?).map_err(|_| "reference instruction exceeds u32")?;
    let next_pc = number(&mut fields)?;
    let mut registers = [0; 32];
    for reg in &mut registers {
        *reg = number(&mut fields)?;
    }
    if registers[0] != 0 {
        return Err("reference violated x0".into());
    }
    let memory = match number(&mut fields)? {
        0 => None,
        1 => {
            let write = match fields.next() {
                Some("read") => false,
                Some("write") => true,
                _ => return Err("reference invalid memory kind".into()),
            };
            let address = number(&mut fields)?;
            let physical_address = number(&mut fields)?;
            let size = number(&mut fields)?;
            if !matches!(size, 1 | 2 | 4 | 8) {
                return Err("reference invalid memory width".into());
            }
            let value = number(&mut fields)?;
            if size < 8 && value >> (size * 8) != 0 {
                return Err("reference memory value exceeds width".into());
            }
            Some(MemoryEffect {
                address,
                physical_address,
                write,
                data: value.to_le_bytes()[..size as usize].to_vec(),
            })
        }
        _ => return Err("reference returned multiple memory effects".into()),
    };
    let machine = match fields.next() {
        None => None,
        Some("machine") => Some(parse_machine(&mut fields)?),
        Some(_) => return Err("reference extra state fields".into()),
    };
    if fields.next().is_some() {
        return Err("reference extra machine fields".into());
    }
    Ok(Retirement {
        pc,
        instruction,
        next_pc,
        registers,
        memory,
        service: None,
        machine,
        clock: None,
    })
}

fn parse_machine(
    fields: &mut std::str::SplitWhitespace<'_>,
) -> Result<crate::machine::Snapshot, String> {
    Ok(crate::machine::Snapshot {
        privilege: number(fields)?,
        mstatus: number(fields)?,
        mie: number(fields)?,
        mip: number(fields)?,
        mtvec: number(fields)?,
        mscratch: number(fields)?,
        mepc: number(fields)?,
        mcause: number(fields)?,
        mtval: number(fields)?,
        medeleg: number(fields)?,
        mideleg: number(fields)?,
        stvec: number(fields)?,
        sscratch: number(fields)?,
        sepc: number(fields)?,
        scause: number(fields)?,
        stval: number(fields)?,
        mcounteren: number(fields)?,
        scounteren: number(fields)?,
        satp: number(fields)?,
        mcountinhibit: number(fields)?,
        menvcfg: number(fields)?,
        senvcfg: number(fields)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_values_must_fit_the_reported_width() {
        for kind in ["read", "write"] {
            for width in [1, 2, 4, 8] {
                let prefix = format!(
                    "state 4096 19 4100{} 1 {kind} 8192 12288 {width}",
                    " 0".repeat(32)
                );
                let limit = 1u128 << (8 * width);
                let state = parse_state(&format!("{prefix} {}", limit - 1)).unwrap();
                assert_eq!(state.memory.unwrap().data, vec![255; width]);
                assert!(parse_state(&format!("{prefix} {limit}")).is_err());
            }
        }
    }

    #[test]
    fn wire_parser_rejects_partial_extra_and_invalid_state() {
        let valid = format!("state 4096 19 4100{} 0", " 0".repeat(32));
        assert_eq!(parse_state(&valid).unwrap().next_pc, 4100);
        for invalid in [
            "state 4096".to_string(),
            valid.replace(" 19 ", " 4294967296 "),
            format!("{valid} extra"),
            format!("state 4096 19 4100 1{} 0", " 0".repeat(31)),
            format!(
                "state 4096 19 4100{} 1 read 8192 12288 3 0",
                " 0".repeat(32)
            ),
        ] {
            assert!(parse_state(&invalid).is_err(), "{invalid}");
        }
        let sources: serde_json::Value =
            serde_json::from_str(include_str!("../workloads/am/sources.json")).unwrap();
        assert_eq!(sources["spike"]["commit"].as_str(), Some(SPIKE_COMMIT));
    }
}

//! Real reference tests are opt-in; process-failure tests need no Spike library.
use gem5rs::{
    difftest::{Config, Driver, PROTOCOL_VERSION, Platform, Reference, SPIKE_COMMIT},
    elf::{Image, Segment},
    experiment::Exit,
    m5,
    observation::{MemoryEffect, Observer, Retirement},
    riscv::{self, Access, Response, Step, isa::ISA},
};
const BASE: u64 = 0x8000_0000;
fn config() -> Config {
    Config {
        adapter: std::env::var("GEM5RS_SPIKE_ADAPTER").expect("run bash tools/check-spike.sh"),
        timeout_ms: 5000,
        expected_exit_code: 0,
        expected_failure: false,
        allow_instruction_limit: false,
    }
}
fn image(words: &[u32]) -> Image {
    Image {
        entry: BASE,
        stack: BASE + 4000..BASE + 4096,
        segments: vec![Segment {
            address: BASE,
            data: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            zero_fill: 4096 - words.len() as u64 * 4,
        }],
    }
}
fn ordinary(pc: u64, word: u32, regs: &mut [u64; 32], ram: &mut [u8]) -> Retirement {
    let mut memory = None;
    let commit = match riscv::execute(pc, word, regs).unwrap() {
        Step::Commit(commit) => commit,
        Step::Memory(pending) => match pending.access() {
            Access::Read { address, size } => {
                let data =
                    ram[(*address - BASE) as usize..(*address - BASE) as usize + size].to_vec();
                memory = Some(MemoryEffect {
                    address: *address,
                    physical_address: *address,
                    write: false,
                    data: data.clone(),
                });
                pending.complete(Response::ReadData(&data)).unwrap()
            }
            Access::Write { address, data } => {
                ram[(*address - BASE) as usize..(*address - BASE) as usize + data.len()]
                    .copy_from_slice(data);
                memory = Some(MemoryEffect {
                    address: *address,
                    physical_address: *address,
                    write: true,
                    data: data.clone(),
                });
                pending.complete(Response::WriteAck).unwrap()
            }
            Access::Atomic { .. } => panic!("expected an ordinary load or store"),
        },
    };
    let mut next_pc = pc;
    commit.apply(&mut next_pc, regs);
    Retirement {
        pc,
        instruction: word,
        next_pc,
        registers: *regs,
        memory,
        service: None,
        machine: None,
        clock: None,
    }
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn real_reference_handles_normal_special_normal_and_consecutive_syncs() {
    let words = [
        0x00000097,
        0x00700513,
        0x10a0b023,
        0x0000100f,
        0x1000b603,
        m5::Operation::Rpns.instruction(),
        m5::Operation::Rpns.instruction(),
        0x00c506b3,
        m5::Operation::Exit.instruction(),
    ];
    let image = image(&words);
    for corrupt in [None, Some(5), Some(8)] {
        let mut driver =
            Driver::start(config(), BASE..BASE + 4096, &image, Platform::default()).unwrap();
        let mut regs = image.initial_registers();
        let mut ram = vec![0; 4096];
        for (index, word) in words.into_iter().enumerate() {
            let pc = BASE + index as u64 * 4;
            let record = if let Some(service) = m5::Operation::decode(word) {
                regs[m5::RESULT] = index as u64;
                if corrupt == Some(index) {
                    regs[15] ^= 1;
                }
                Retirement {
                    pc,
                    instruction: word,
                    next_pc: pc + 4,
                    registers: regs,
                    memory: None,
                    service: Some(service),
                    machine: None,
                    clock: None,
                }
            } else {
                ordinary(pc, word, &mut regs, &mut ram)
            };
            if corrupt == Some(index) {
                assert!(driver.retired(&record).unwrap_err().contains("x15"));
                break;
            }
            driver.retired(&record).unwrap();
        }
        if corrupt.is_some() {
            continue;
        }
        let stats = driver
            .finish(Some(Exit {
                code: 0,
                failed: false,
            }))
            .unwrap();
        assert_eq!(
            (stats.compared, stats.synced_m5, stats.passed),
            (6, 3, true)
        );
        assert_eq!(
            driver.finish(None).unwrap_err(),
            "difftest already finished"
        );
        assert_eq!(
            driver.interrupt_lines(0).unwrap_err(),
            "difftest already finished"
        );
    }
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn injected_alu_branch_store_address_and_data_errors_fail_before_later_sync() {
    let words = [
        0x00000097,
        0x00700513,
        0x10a0b023,
        0x00000463,
        m5::Operation::Rpns.instruction(),
    ];
    for mutation in 0..4 {
        let image = image(&words);
        let mut driver =
            Driver::start(config(), BASE..BASE + 4096, &image, Platform::default()).unwrap();
        let mut regs = image.initial_registers();
        let mut ram = vec![0; 4096];
        let bad_index = [1, 3, 2, 2][mutation];
        for (index, &word) in words.iter().enumerate().take(bad_index + 1) {
            let mut record = ordinary(BASE + index as u64 * 4, word, &mut regs, &mut ram);
            if index == bad_index {
                match mutation {
                    0 => record.registers[10] ^= 1,
                    1 => record.next_pc += 4,
                    2 => record.memory.as_mut().unwrap().address += 8,
                    3 => record.memory.as_mut().unwrap().data[0] ^= 1,
                    _ => unreachable!(),
                }
                let failure = driver.retired(&record).unwrap_err();
                assert!(failure.contains("first difference"));
                let later = Retirement {
                    pc: record.next_pc,
                    instruction: m5::Operation::Rpns.instruction(),
                    next_pc: record.next_pc + 4,
                    registers: regs,
                    memory: None,
                    service: Some(m5::Operation::Rpns),
                    machine: None,
                    clock: None,
                };
                assert_eq!(driver.retired(&later).unwrap_err(), failure);
                assert_eq!(
                    driver
                        .finish(Some(Exit {
                            code: 0,
                            failed: false
                        }))
                        .unwrap_err(),
                    failure
                );
            } else {
                driver.retired(&record).unwrap();
            }
        }
    }
}

fn state(command: &str, pc: u64) -> String {
    format!("{command} {pc}{}", " 0".repeat(32))
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn device_read_input_must_fit_the_access_width() {
    for (width, load) in [
        (1, "83400000"),
        (2, "83500000"),
        (4, "83600000"),
        (8, "83300000"),
    ] {
        let limit = 1u128 << (8 * width);
        for value in [limit - 1, limit] {
            let mut reference = Reference::start(&config()).unwrap();
            let init = state(&format!("init {ISA} bare {BASE} 4096"), BASE);
            assert_eq!(reference.exchange(init).unwrap(), "ok");
            assert_eq!(
                reference.exchange(format!("load {BASE} {load}")).unwrap(),
                "ok"
            );
            let reply = reference.exchange(format!("step-io 0 read {width} {value}"));
            if value < limit {
                let reply = reply.unwrap();
                assert!(reply.ends_with(&format!(" 1 read 0 0 {width} {value}")));
                assert_eq!(reply.split_whitespace().nth(5).unwrap(), value.to_string());
                reference.finish().unwrap();
            } else {
                let expected = if width == 8 {
                    "invalid unsigned integer"
                } else {
                    "device value exceeds width"
                };
                assert!(reply.unwrap_err().contains(expected));
            }
        }
    }
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn architectural_faults_are_compared_and_never_become_successful_exits() {
    use riscv::{AccessKind, Fault, FaultReason};
    for (word, reason, address) in [
        (0x00100073, FaultReason::Breakpoint, None),
        (
            0xabcd0001,
            FaultReason::IllegalInstruction(0xabcd0001),
            None,
        ),
        (0x00000073, FaultReason::EnvironmentCall, None),
        (
            0xffffffff,
            FaultReason::IllegalInstruction(0xffffffff),
            None,
        ),
        (
            0x00003083,
            FaultReason::AccessFault(AccessKind::Read),
            Some(0),
        ),
        (
            0x00003023,
            FaultReason::AccessFault(AccessKind::Write),
            Some(0),
        ),
    ] {
        let image = image(&[word]);
        let mut driver =
            Driver::start(config(), BASE..BASE + 4096, &image, Platform::default()).unwrap();
        driver
            .faulted(&Fault {
                pc: BASE,
                reason,
                address,
            })
            .unwrap();
        assert!(
            driver
                .finish(Some(Exit {
                    code: 0,
                    failed: false
                }))
                .unwrap_err()
                .contains("fault matched reference")
        );
    }
    let image = image(&[0x00100513]); // Reference executes normally; DUT falsely faults.
    let mut driver =
        Driver::start(config(), BASE..BASE + 4096, &image, Platform::default()).unwrap();
    assert!(
        driver
            .faulted(&Fault {
                pc: BASE,
                reason: FaultReason::Breakpoint,
                address: None
            })
            .unwrap_err()
            .contains("first fault difference")
    );
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn rejected_observations_and_completions_keep_the_first_failure() {
    let guest = image(&[0x13]);
    let success = Some(Exit {
        code: 0,
        failed: false,
    });
    let verify = |allow_instruction_limit, inject: fn(&mut Driver) -> String| {
        let mut driver = Driver::start(
            Config {
                allow_instruction_limit,
                ..config()
            },
            BASE..BASE + 4096,
            &guest,
            Platform::default(),
        )
        .unwrap();
        let first = inject(&mut driver);
        assert_eq!(driver.finish(success).unwrap_err(), first);
        assert_eq!(driver.finish_instruction_limit().unwrap_err(), first);
        assert_eq!(driver.interrupt_lines(0).unwrap_err(), first);
        let commit = ordinary(BASE, 0x13, &mut guest.initial_registers(), &mut []);
        assert_eq!(driver.retired(&commit).unwrap_err(), first);
    };
    verify(true, |driver| driver.interrupt_lines(1 << 7).unwrap_err());
    verify(true, |driver| {
        driver
            .faulted(&riscv::Fault {
                pc: BASE,
                reason: riscv::FaultReason::ResponseMismatch(riscv::AccessKind::Read),
                address: Some(BASE),
            })
            .unwrap_err()
    });
    verify(true, |driver| driver.finish(None).unwrap_err());
    verify(false, |driver| {
        driver.finish_instruction_limit().unwrap_err()
    });
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn console_and_legacy_exit_are_decoded_before_sync() {
    for legacy in [false, true] {
        let store = if legacy { 0x00a1b023 } else { 0x00a18023 };
        let words = [
            0x000011b7,
            0x04100513,
            store,
            0x00000513,
            m5::Operation::Exit.instruction(),
        ];
        let image = image(&words);
        let mut config = config();
        if legacy {
            config.expected_exit_code = 65;
        }
        let platform = if legacy {
            Platform {
                console: vec![],
                exit: vec![(4096, 8)],
                ..Default::default()
            }
        } else {
            Platform {
                console: vec![4096],
                exit: vec![],
                ..Default::default()
            }
        };
        let mut driver = Driver::start(config, BASE..BASE + 4096, &image, platform).unwrap();
        let mut regs = image.initial_registers();
        let mut ram = vec![0; 4096];
        for (index, &word) in words.iter().take(2).enumerate() {
            driver
                .retired(&ordinary(
                    BASE + 4 * index as u64,
                    word,
                    &mut regs,
                    &mut ram,
                ))
                .unwrap();
        }
        let mut record = Retirement {
            pc: BASE + 8,
            instruction: store,
            next_pc: BASE + 12,
            registers: regs,
            memory: Some(MemoryEffect {
                address: 4096,
                physical_address: 4096,
                write: true,
                data: if legacy {
                    65u64.to_le_bytes().to_vec()
                } else {
                    vec![65]
                },
            }),
            service: None,
            machine: None,
            clock: None,
        };
        driver.retired(&record).unwrap();
        if !legacy {
            driver
                .retired(&ordinary(BASE + 12, words[3], &mut regs, &mut ram))
                .unwrap();
            record = Retirement {
                pc: BASE + 16,
                instruction: words[4],
                next_pc: BASE + 20,
                registers: regs,
                memory: None,
                service: Some(m5::Operation::Exit),
                machine: None,
                clock: None,
            };
            driver.retired(&record).unwrap();
        }
        let stats = driver
            .finish(Some(Exit {
                code: if legacy { 65 } else { 0 },
                failed: false,
            }))
            .unwrap();
        assert_eq!(
            (stats.synced_console, stats.synced_exit),
            if legacy { (0, 1) } else { (1, 0) }
        );
    }
    // An ordinary RAM store with a corrupted DUT address must not become a skip.
    let words = [0x00000097, 0x10a08023];
    let image = image(&words);
    let mut driver = Driver::start(
        config(),
        BASE..BASE + 4096,
        &image,
        Platform {
            console: vec![4096],
            exit: vec![],
            ..Default::default()
        },
    )
    .unwrap();
    let mut regs = image.initial_registers();
    let mut ram = vec![0; 4096];
    driver
        .retired(&ordinary(BASE, words[0], &mut regs, &mut ram))
        .unwrap();
    let mut store = ordinary(BASE + 4, words[1], &mut regs, &mut ram);
    let effect = store.memory.as_mut().unwrap();
    effect.address = 4096;
    effect.physical_address = 4096;
    assert!(driver.retired(&store).unwrap_err().contains("memory DUT="));
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn protocol_rejects_invalid_initial_state_and_reports_traps() {
    let mut reference = Reference::start(&config()).unwrap();
    assert!(
        reference
            .exchange(state("init rv64im bare 2147483648 4096", BASE))
            .unwrap_err()
            .contains("unsupported ISA")
    );
    for pc in [BASE, BASE, BASE + 2] {
        let mut reference = Reference::start(&config()).unwrap();
        let init = reference.exchange(state(&format!("init {ISA} bare {BASE} 4096"), pc));
        if pc != BASE {
            assert!(init.unwrap_err().contains("invalid PC/x0"));
            continue;
        }
        assert_eq!(init.unwrap(), "ok");
        assert_eq!(
            reference.exchange(format!("load {BASE} 73001000")).unwrap(),
            "ok"
        );
        let fault = reference.exchange("step".into()).unwrap();
        assert!(fault.starts_with(&format!("fault {BASE} 1048691 3 {BASE} ")));
        assert_eq!(fault.split_whitespace().count(), 6);
    }
    let mut reference = Reference::start(&config()).unwrap();
    let bad = format!("init {ISA} bare {BASE} 4096 {BASE} 1{}", " 0".repeat(31));
    assert!(
        reference
            .exchange(bad)
            .unwrap_err()
            .contains("invalid PC/x0")
    );
}

#[cfg(unix)]
mod process_failures {
    use super::*;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };
    struct Script(PathBuf);
    impl Script {
        fn new(body: &str) -> Self {
            static SEQUENCE: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "gem5rs-reference-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }
        fn config(&self) -> Config {
            Config {
                adapter: self.0.to_str().unwrap().into(),
                timeout_ms: 2000,
                expected_exit_code: 0,
                expected_failure: false,
                allow_instruction_limit: false,
            }
        }
    }
    impl Drop for Script {
        fn drop(&mut self) {
            fs::remove_file(&self.0).unwrap();
        }
    }
    #[test]
    fn rejects_wrong_handshake_eof_oversize_and_timeout() {
        for (script, expected) in [
            (
                "printf 'hello 2 wrong rv64i pc_gpr_mem\\n'",
                "handshake mismatch",
            ),
            ("exit 42", "EOF"),
            ("printf '%20000s\\n' x", "oversized"),
            ("exec sleep 60", "timeout"),
        ] {
            // Consume the request before closing stdin so this tests the response path.
            let script = Script::new(&format!("read request\n{script}"));
            let start = Instant::now();
            let error = Reference::start(&script.config())
                .err()
                .expect("reference must fail");
            assert!(error.contains(expected), "{error}");
            assert!(start.elapsed() < Duration::from_secs(3));
        }
    }

    #[test]
    fn timeout_closes_the_session_when_a_descendant_keeps_the_pipe_open() {
        use rustix::process::{Pid, test_kill_process};

        for (response, expected) in [("", "response timeout"), ("echo bye", "shutdown timeout")] {
            let script = Script::new(&format!(
                "read request
echo 'hello {PROTOCOL_VERSION} {SPIKE_COMMIT} pc_gpr_mem_msu'
read request
echo $$
read request
(sleep 4 && echo survived >&3) 3>>\"$0\" &
{response}
wait"
            ));
            let mut reference = Reference::start(&script.config()).unwrap();
            let pid = reference.exchange("pid".into()).unwrap().parse().unwrap();
            let adapter = Pid::from_raw(pid).unwrap();
            test_kill_process(adapter).unwrap();
            let start = Instant::now();
            let error = reference.finish().unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("cleanup failed"), "{error}");
            assert_eq!(test_kill_process(adapter), Err(rustix::io::Errno::SRCH));
            assert_eq!(reference.finish().unwrap_err(), "reference already closed");
            drop(reference);
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(4500).saturating_sub(start.elapsed()));
            assert!(
                !fs::read_to_string(&script.0)
                    .unwrap()
                    .ends_with("survived\n")
            );
        }
    }

    fn scripted_driver(word: u32, response: &str) -> Driver {
        let script = Script::new(&format!(
            "read request
echo 'hello {PROTOCOL_VERSION} {SPIKE_COMMIT} pc_gpr_mem_msu'
read request
echo ok
read request
echo ok
read request
{response}"
        ));
        Driver::start(
            script.config(),
            BASE..BASE + 4096,
            &image(&[word]),
            Platform::default(),
        )
        .unwrap()
    }

    #[test]
    fn matching_fetch_word_cannot_hide_an_incorrect_illegal_instruction_trap_value() {
        let word = 0xabcd_0001;
        let mut driver =
            scripted_driver(word, &format!("echo 'fault {BASE} {word} 2 {BASE} {word}'"));
        let error = driver
            .faulted(&riscv::Fault {
                pc: BASE,
                reason: riscv::FaultReason::IllegalInstruction(word),
                address: None,
            })
            .unwrap_err();
        assert!(error.contains("first fault difference"), "{error}");
    }

    #[test]
    fn abnormal_exit_after_bye_is_not_success() {
        let mut driver = scripted_driver(0x13, "echo bye\nexit 42");
        let exit = Some(Exit {
            code: 0,
            failed: false,
        });
        let error = driver.finish(exit).unwrap_err();
        assert!(error.contains("abnormal exit"), "{error}");
        assert_eq!(driver.finish(exit).unwrap_err(), error);
        assert_eq!(driver.finish_instruction_limit().unwrap_err(), error);
    }
}

fn csr(address: u32, rd: u32, rs1: u32, op: u32) -> u32 {
    address << 20 | rs1 << 15 | op << 12 | rd << 7 | 0x73
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Corruption {
    StaleControl,
    ClockRegister,
    Csr,
    CsrAfterM5,
    CsrAfterMmio,
    MmioAddress,
    RamPhysical,
    MmioPhysical,
    MmioWidth,
    MmioRegister,
    Irq,
    Mepc,
    Mstatus,
}

struct MachineObserver {
    driver: std::rc::Rc<std::cell::RefCell<Driver>>,
    corrupt: Option<Corruption>,
}
impl Observer for MachineObserver {
    fn retired(&mut self, retirement: &Retirement) -> Result<(), String> {
        let mut record = retirement.clone();
        if self.corrupt == Some(Corruption::StaleControl) && record.pc == BASE {
            record.machine =
                Some(gem5rs::machine::Machine::with_sv39(Default::default()).snapshot());
        }
        if self.corrupt == Some(Corruption::ClockRegister) && record.clock.is_some() {
            let rd = ((record.instruction >> 7) & 31) as usize;
            record.registers[rd] ^= 1;
        }
        if self.corrupt == Some(Corruption::Csr)
            || (self.corrupt == Some(Corruption::CsrAfterM5) && record.service.is_some())
            || (self.corrupt == Some(Corruption::CsrAfterMmio) && record.memory.is_some())
        {
            record.machine.as_mut().unwrap().mscratch ^= 1;
        }
        if let Some(memory) = &mut record.memory
            && !memory.write
        {
            match self.corrupt {
                Some(Corruption::MmioAddress) => memory.address += 8,
                Some(Corruption::RamPhysical) if memory.physical_address >= BASE => {
                    memory.physical_address += 8;
                }
                Some(Corruption::MmioPhysical) if memory.physical_address == 4096 => {
                    memory.physical_address += 8;
                }
                Some(Corruption::MmioWidth) => {
                    memory.data.truncate(4);
                }
                Some(Corruption::MmioRegister) => record.registers[6] ^= 1,
                _ => {}
            }
        }
        self.driver.borrow_mut().retired(&record)
    }
    fn interrupt_lines(&mut self, levels: u64) -> Result<(), String> {
        self.driver
            .borrow_mut()
            .interrupt_lines(if self.corrupt == Some(Corruption::Irq) {
                0
            } else {
                levels
            })
    }
    fn trapped(&mut self, trap: &gem5rs::observation::Trap) -> Result<(), String> {
        let mut record = trap.clone();
        if self.corrupt == Some(Corruption::Mepc) {
            record.machine.mepc += 4;
        }
        if self.corrupt == Some(Corruption::Mstatus) {
            record.machine.mstatus ^= 128;
        }
        self.driver.borrow_mut().trapped(&record)
    }
}

fn timer_line() -> gem5rs::timer::Line {
    std::rc::Rc::new(std::cell::RefCell::new(gem5rs::timer::Timer::new(
        std::num::NonZeroU64::MIN,
    )))
}

fn machine_run(
    words: &[u32],
    timer: Option<gem5rs::timer::Line>,
    sv39: bool,
    corrupt: Option<Corruption>,
) -> Result<gem5rs::difftest::Statistics, String> {
    use gem5rs::{cpu::BlockingCore, experiment, memory, timer as clock};
    use std::{cell::RefCell, num::NonZeroU64, rc::Rc};
    let image = image(words);
    let driver = Rc::new(RefCell::new(Driver::start(
        config(),
        BASE..BASE + 4096,
        &image,
        Platform {
            machine_mode: true,
            sv39,
            timers: if timer.is_some() { vec![4096] } else { vec![] },
            ..Default::default()
        },
    )?));
    let mut cpu = BlockingCore::new(
        BASE,
        BASE + 4096,
        gem5rs::clock::CpuClock::new(gem5rs::clock::Tick(1)).unwrap(),
    )
    .with_machine_mode(true)
    .with_experiment(
        experiment::Experiment::new(experiment::Config {
            tick_femtoseconds: 1000,
            instruction_budget: 1000,
        })
        .unwrap(),
    )
    .with_observer(MachineObserver {
        driver: driver.clone(),
        corrupt,
    });
    if sv39 {
        cpu = cpu.with_sv39(Default::default());
    }
    let mut bus = memory::System::new(vec![0]).unwrap();
    bus.mount(memory::Route {
        base: BASE,
        target: memory::Target::FixedRam {
            bandwidth: None,
            issue_interval: gem5rs::clock::Tick(0),
            size_bytes: 4096,
            latency: 1,
            capacity: 1,
        },
    })
    .unwrap();
    if let Some(line) = timer {
        cpu = cpu.with_timer(line.clone());
        bus.mount(memory::MemoryMount::device(
            gem5rs::address::PhysicalAddress(4096),
            16,
            memory::FixedTarget::new(
                &[1],
                clock::Mmio {
                    timer: line,
                    latency: NonZeroU64::new(3).unwrap(),
                },
            )
            .unwrap(),
        ))
        .unwrap();
    }
    bus.load_ram(BASE, &image.segments[0].data).unwrap();
    bus.add_cpu_source(0, 0, &mut cpu).unwrap();
    let run = bus
        .run(memory::RunLimits {
            events: 20000,
            ticks: 10000,
        })
        .unwrap();
    if let Some(error) = cpu.observation_error() {
        // The first mismatch remains fatal even if someone attempts to finish.
        assert!(
            driver
                .borrow_mut()
                .finish(Some(Exit {
                    code: 0,
                    failed: false
                }))
                .is_err()
        );
        return Err(error.to_owned());
    }
    assert_eq!(run.stop, memory::StopReason::Exit(0), "{:?}", cpu.fault());
    driver
        .borrow_mut()
        .finish(cpu.experiment().and_then(experiment::Experiment::exit))
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn control_csr_writes_are_checked_without_guest_readback() {
    for instruction in [
        csr(0x320, 0, 1, 6),
        csr(0x320, 0, 4, 6),
        csr(0x30a, 0, 1, 6),
        csr(0x30a, 0, 0, 1),
        csr(0x10a, 0, 1, 6),
    ] {
        let words = [instruction, m5::Operation::Exit.instruction()];
        machine_run(&words, None, true, None).unwrap();
        let error = machine_run(&words, None, true, Some(Corruption::StaleControl))
            .expect_err("stale control CSR went undetected");
        assert!(
            error.contains("machine CSR state"),
            "{instruction:#x}: {error}"
        );
    }
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn machine_csrs_synchronous_traps_and_mret_are_independently_compared() {
    let mut words = vec![
        0x00000097,
        0x08008093,
        csr(0x305, 0, 1, 1),
        csr(0x340, 0, 7, 5),
        csr(0x340, 8, 0, 2),
        0x00000073, // ecall
        0x00700313,
        m5::Operation::Exit.instruction(),
    ];
    words.resize(32, 0);
    words.extend([
        csr(0x342, 20, 0, 2),
        csr(0x341, 21, 0, 2),
        0x004a8a93,
        csr(0x341, 0, 21, 1),
        0x30200073,
    ]);
    let stats = machine_run(&words, None, false, None).unwrap();
    assert_eq!(stats.traps, 1);
    assert!(stats.csr_compared > 10);
    for corrupt in [
        Corruption::Csr,
        Corruption::Mepc,
        Corruption::Mstatus,
        Corruption::CsrAfterM5,
    ] {
        assert!(
            machine_run(&words, None, false, Some(corrupt))
                .unwrap_err()
                .contains("difference")
        );
    }
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn timer_mmio_is_synchronized_but_interrupt_entry_and_return_are_compared() {
    let mut words = vec![
        0x00000097,
        0x08008093,
        csr(0x305, 0, 1, 1),
        0x000011b7,
        csr(0x344, 0, 2, 6),
        0x06400213,
        0x0041b423, // timer deadline 100
        0x08000293,
        csr(0x304, 0, 5, 2),
        csr(0x300, 0, 8, 6),
        0x0001b303, // ld x6,mtime
        csr(0xc01, 6, 0, 2),
        0x06400393, // 100 iterations guarantee deadline crosses
        0xfff38393,
        0xfe039ee3,
        m5::Operation::Exit.instruction(),
    ];
    words.resize(32, 0);
    words.extend([
        csr(0x342, 20, 0, 2),
        csr(0x341, 21, 0, 2),
        0xfff00213,
        0x0041b423,
        0x30200073,
    ]);
    let stats = machine_run(&words, Some(timer_line()), false, None).unwrap();
    assert_eq!(stats.interrupts, 1);
    assert_eq!(stats.synced_mmio, 3);
    for corrupt in [
        Corruption::ClockRegister,
        Corruption::MmioAddress,
        Corruption::MmioWidth,
        Corruption::MmioRegister,
        Corruption::CsrAfterMmio,
    ] {
        assert!(
            machine_run(&words, Some(timer_line()), false, Some(corrupt))
                .unwrap_err()
                .contains("difference")
        );
    }
    assert!(
        machine_run(&words, Some(timer_line()), false, Some(Corruption::Irq))
            .unwrap_err()
            .contains("trap")
    );
}

fn sv39_boot(code_pte: u32) -> Vec<u32> {
    vec![
        0x0200006f,
        0,
        0xcf,
        0,
        code_pte,
        0,
        0,
        0,
        0xfff00093,
        csr(0x3b0, 0, 1, 1),
        0x01f00093,
        csr(0x3a0, 0, 1, 1),
        0x00000117,
        0x00c15113,
        0x00100093,
        0x03f09093,
        0x00116133,
        csr(0x180, 0, 2, 1),
        0x00100093,
        0x00b09093,
        csr(0x300, 0, 1, 1),
    ]
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn interrupt_before_first_supervisor_fetch_leaves_code_pte_unaccessed() {
    let mut words = sv39_boot(0x2000008f);
    words.extend([
        csr(0x304, 0, 2, 6),
        csr(0x344, 0, 2, 6),
        0x00000297,
        0x01428293,
        csr(0x305, 0, 5, 1),
        csr(0x341, 0, 5, 1),
        0x30200073,
        0x00000317,
        0x00c35313,
        0x00c31313,
        0x01033383,
        0x0403f393,
        0x00038463,
        0x00000073,
        m5::Operation::Exit.instruction(),
    ]);
    let stats = machine_run(&words, None, true, None).unwrap();
    assert_eq!((stats.interrupts, stats.traps), (1, 0));
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn sv39_nonidentity_timer_reads_and_writes_use_the_translated_device_address() {
    let mut words = sv39_boot(0x200000cf);
    words.extend([
        0x00000297,
        0x01028293,
        csr(0x341, 0, 5, 1),
        0x30200073,
        0x400010b7,
        0x0000b303,
        0xfff00393,
        0x0070b423,
        0x0080b303,
        0x0002a403,
        m5::Operation::Exit.instruction(),
    ]);
    let stats = machine_run(&words, Some(timer_line()), true, None).unwrap();
    assert_eq!((stats.synced_mmio, stats.traps), (3, 0));
    for corruption in [Corruption::RamPhysical, Corruption::MmioPhysical] {
        let error = machine_run(&words, Some(timer_line()), true, Some(corruption)).unwrap_err();
        assert!(error.contains("first difference"), "{error}");
    }
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn skipping_exit_cannot_hide_an_eligible_machine_interrupt() {
    let words = [
        0xfff00093,
        csr(0x304, 0, 1, 2),
        csr(0x300, 0, 8, 6),
        m5::Operation::Exit.instruction(),
    ];
    let bytes: String = words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .map(|b| format!("{b:02x}"))
        .collect();
    for cause in [3, 7, 11] {
        let mut reference = Reference::start(&config()).unwrap();
        let init = state(&format!("init {ISA} msu {BASE} 4096"), BASE);
        assert_eq!(reference.exchange(init).unwrap(), "ok");
        assert_eq!(
            reference.exchange(format!("load {BASE} {bytes}")).unwrap(),
            "ok"
        );
        for _ in 0..3 {
            assert!(
                reference
                    .exchange("step".into())
                    .unwrap()
                    .starts_with("state ")
            );
        }
        assert_eq!(
            reference
                .exchange(format!("interrupts {}", 1 << cause))
                .unwrap(),
            "ok"
        );
        assert!(
            reference
                .exchange("inspect".into())
                .unwrap_err()
                .contains("eligible interrupt")
        );
    }
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn interrupt_inputs_cannot_overwrite_guest_pending_bits() {
    let mut reference = Reference::start(&config()).unwrap();
    let init = state(&format!("init {ISA} msu {BASE} 4096"), BASE);
    assert_eq!(reference.exchange(init).unwrap(), "ok");
    assert!(
        reference
            .exchange("interrupts 2".into())
            .unwrap_err()
            .contains("unsupported interrupt input")
    );
}

#[test]
#[ignore = "run devenv shell -- bash tools/check-spike.sh"]
fn machine_external_and_software_interrupts_preempt_exit_in_priority_order() {
    use gem5rs::{
        address::PhysicalAddress,
        clock::Tick,
        devices::{Kind, Platform},
        memory::{FixedDevice, Operation, Request, ResponseResult, TargetCompletion},
        timer::ClockConfig,
    };
    use std::{cell::RefCell, num::NonZeroU64};

    let one = NonZeroU64::MIN;
    let platform = Platform::new(
        ClockConfig::Simulated { tick_period: one },
        1,
        1,
        one,
        one,
        vec![],
        vec![],
    )
    .unwrap();
    let output = RefCell::default();
    for (kind, offset, data) in [
        (Kind::Plic, 4, 1u32.to_le_bytes().to_vec()),
        (Kind::Plic, 0x2000, 2u32.to_le_bytes().to_vec()),
        (Kind::Uart, 1, vec![2]),
        (Kind::Clint, 0, 1u32.to_le_bytes().to_vec()),
    ] {
        let request = Request {
            source: 0,
            initiator: Some(0),
            id: 0,
            address: PhysicalAddress(offset as u64),
            operation: Operation::Write { data },
            priority: 0,
        };
        let mut target = platform.target(kind, one, &output);
        assert_eq!(target.select_lane(offset, &request), Ok(0));
        assert!(matches!(
            target.complete(Tick(0), offset, &request),
            TargetCompletion::Respond(ResponseResult::WriteAck)
        ));
    }
    assert_eq!(platform.timer().borrow().interrupts(0), 0x808);
    let mut words = vec![
        0x00000097,
        0x08008093,
        csr(0x305, 0, 1, 1),
        0x80800293,
        csr(0x304, 0, 5, 1),
        csr(0x300, 0, 8, 6),
        m5::Operation::Exit.instruction(),
    ];
    words.resize(32, 0);
    words.extend([
        csr(0x342, 5, 0, 2),
        0x00100313,
        0x00531333,
        csr(0x304, 0, 6, 3),
        0x30200073,
    ]);
    let mismatch =
        machine_run(&words, Some(platform.timer()), false, Some(Corruption::Irq)).unwrap_err();
    assert!(mismatch.contains("machine CSR state"), "{mismatch}");
    let stats = machine_run(&words, Some(platform.timer()), false, None).unwrap();
    assert_eq!(stats.interrupts, 2);
    assert_eq!(stats.synced_m5, 1);
}

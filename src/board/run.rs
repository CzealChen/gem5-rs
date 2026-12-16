use super::graph::{Core, MountTarget, Plan, Scheduled, Source};
use super::{EncodeSnafu, EngineSnafu, RunError};
use crate::{
    address::PhysicalAddress,
    cpu::{BlockingCore, CoreModel, CoreReport},
    memory,
};
use serde::Serialize;
use snafu::ResultExt;
use std::{cell::RefCell, collections::BTreeMap};

struct SourcePorts<S> {
    source: S,
    split: bool,
}

impl<S: memory::Source> memory::Source for SourcePorts<S> {
    fn is_reactive(&self) -> bool {
        self.source.is_reactive()
    }

    fn request_window(&self) -> std::num::NonZeroUsize {
        self.source.request_window()
    }

    fn output(&self, operation: &memory::Operation) -> usize {
        usize::from(self.split && !matches!(operation, memory::Operation::Fetch { .. }))
    }

    fn has_pending_work(&self) -> bool {
        self.source.has_pending_work()
    }

    fn on_stop(&mut self) {
        self.source.on_stop();
    }

    fn on_withdraw(&mut self, at: crate::clock::Tick, id: u64) {
        self.source.on_withdraw(at, id);
    }

    fn on_event(&mut self, at: u64, event: memory::SourceEvent) -> Vec<memory::SourceAction> {
        self.source.on_event(at, event)
    }
}

impl<S: memory::CpuSource> memory::CpuSource for SourcePorts<S> {
    fn checkpoint_ready(&self) -> bool {
        self.source.checkpoint_ready()
    }
    fn pause_fetch(&mut self, paused: bool) {
        self.source.pause_fetch(paused)
    }

    fn save_cpu(&self) -> Result<serde_json::Value, String> {
        self.source.save_cpu()
    }
    fn restore_cpu(&mut self, state: serde_json::Value) -> Result<(), String> {
        self.source.restore_cpu(state)
    }

    fn next_interrupt_wake(&self, at: u64) -> Option<memory::InterruptWake> {
        self.source.next_interrupt_wake(at)
    }
    fn buffered_byte(&self, address: u64) -> Option<u8> {
        self.source.buffered_byte(address)
    }
    fn buffered_writes(&self) -> (usize, Option<u64>) {
        self.source.buffered_writes()
    }
    fn drain_store(&mut self, at: u64) -> Option<memory::SourceAction> {
        self.source.drain_store(at)
    }
    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        self.source.take_roi_boundary()
    }
    fn cpu_counters(&self, at: u64) -> Result<memory::Counters, String> {
        self.source.cpu_counters(at)
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        self.source.defer_exit(code)
    }
}

struct Traffic {
    operations: Vec<Scheduled>,
    priority: u8,
}

impl memory::Source for Traffic {
    fn request_window(&self) -> std::num::NonZeroUsize {
        std::num::NonZeroUsize::new(self.operations.len().max(1)).unwrap()
    }
    fn priority(&self) -> u8 {
        self.priority
    }
    fn on_event(&mut self, _: u64, event: memory::SourceEvent) -> Vec<memory::SourceAction> {
        match event {
            memory::SourceEvent::Wake => self
                .operations
                .drain(..)
                .map(|op| memory::SourceAction::Send {
                    at: op.at,
                    id: op.id,
                    address: crate::address::PhysicalAddress(op.address),
                    operation: op.operation,
                })
                .chain(std::iter::once(memory::SourceAction::FinishInput))
                .collect(),
            memory::SourceEvent::Response(_) => Vec::new(),
        }
    }
}

#[derive(Default, Serialize)]
struct Stats {
    events: u64,
    #[serde(flatten)]
    transactions: memory::TransactionStats,
    committed: u64,
    timer_interrupts: u64,
}

#[derive(Serialize)]
struct Transaction<'a> {
    parent_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    merged_into: Option<(&'a str, u64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_source: Option<&'a str>,
    withdrawn_at: Option<u64>,
    id: u64,
    source: &'a str,
    addr: u64,
    kind: AccessKind,
    size_bytes: usize,
    state: memory::TransactionState,
    arrived_at: u64,
    attempts: &'a [u64],
    retries: &'a [u64],
    accepted_at: Option<u64>,
    completed_at: Option<u64>,
    delivered_at: Option<u64>,
    data: Option<&'a [u8]>,
    fault: Option<memory::Fault>,
}

fn instantiate_core(
    source: &Source,
    access: &std::sync::Arc<memory::access::PortAccess>,
    trace: bool,
    timer: Option<&crate::timer::Line>,
    machine_external: Option<std::rc::Rc<std::cell::Cell<bool>>>,
    reference: Option<&std::rc::Rc<RefCell<crate::difftest::Driver>>>,
    boot: Option<(&super::p6::Boot, &crate::boot_stats::BootStats)>,
) -> Option<Box<dyn CoreModel>> {
    let Source::Core(core) = source else {
        return None;
    };
    let Core {
        image,
        stack_pointer,
        cycle,
        experiment,
        machine_mode,
        sv39,
        five_stage,
        pipeline_config,
        ..
    } = core.as_ref();
    let mut arch = crate::cpu::ArchState::new(image.entry, *stack_pointer).with_trace(trace);
    if let Some(config) = experiment {
        arch = arch.with_experiment(
            crate::experiment::Experiment::new(*config).expect("validated config"),
        );
    }
    if let Some(reference) = reference {
        arch = arch.with_observer(crate::observation::Shared(reference.clone()));
    }
    arch.machine = machine_mode.then(|| {
        sv39.map_or_else(
            crate::machine::Machine::default,
            crate::machine::Machine::with_sv39,
        )
    });
    if let Some((boot, stats)) = boot {
        arch.boot = Some(stats.clone());
        arch = arch.with_boot_arguments(boot.platform.hart, boot.dtb, boot.instructions.get());
    }
    arch.timer = timer.cloned();
    arch.machine_external = machine_external;
    if *five_stage {
        let core = crate::cpu::FiveStageCore::configured(arch, *cycle, *pipeline_config)
            .with_access(access.clone());
        Some(Box::new(core))
    } else {
        Some(Box::new(BlockingCore::from_arch(arch, *cycle)))
    }
}

pub(super) fn run(
    plan: &Plan,
    events: u64,
    ticks: u64,
    trace: bool,
    drain_events: u64,
    execution: Option<super::p6::Execution<'_>>,
) -> Result<String, RunError> {
    execute(
        plan,
        memory::RunLimits { events, ticks },
        trace,
        drain_events,
        execution,
        None,
        |_, _, _| Ok(None),
    )
}

pub(super) fn execute(
    plan: &Plan,
    limits: memory::RunLimits,
    trace: bool,
    drain_events: u64,
    execution: Option<super::p6::Execution<'_>>,
    restored: Option<memory::SystemState>,
    pause: impl FnMut(
        u64,
        crate::clock::Tick,
        &mut memory::System<'_>,
    ) -> Result<Option<memory::RunLimits>, String>,
) -> Result<String, RunError> {
    let (boot, serial) = execution.map_or((None, None), |run| (Some(run.boot), run.serial));
    let driver = start_reference(plan)?;
    let boot_stats =
        boot.map(|b| crate::boot_stats::BootStats::new(b.platform.ram.start, b.payload_entry));
    let platform = boot
        .map(|b| {
            let (rx, trigger) = if serial.is_some() {
                (Vec::new(), Vec::new())
            } else {
                (b.rx.clone(), b.rx_after_tx.clone())
            };
            crate::devices::Platform::new(
                crate::timer::ClockConfig::Simulated {
                    tick_period: b.platform.timer_period,
                },
                b.platform.uart_source,
                b.platform.plic_sources,
                super::performance::MEMORY.ticks_per_second,
                b.platform.uart_hz,
                rx,
                trigger,
            )
        })
        .transpose()?;
    if let Some(serial) = serial {
        platform
            .as_ref()
            .expect("serial requires the P6 platform")
            .attach_serial(serial.rx, serial.tx);
    }
    let timer = platform
        .as_ref()
        .map(crate::devices::Platform::timer)
        .or_else(|| {
            plan.routes.iter().find_map(|mount| match mount.target {
                MountTarget::Timer { clock, .. } => {
                    Some(std::rc::Rc::new(RefCell::new(clock.build())))
                }
                _ => None,
            })
        });
    let dmas = plan
        .sources
        .iter()
        .filter_map(|req| match req.source {
            Source::Dma(config) => {
                Some(crate::devices::dma::MemoryMover::new(config).map(|mover| (req.id, mover)))
            }
            _ => None,
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut cpu = plan.sources.iter().find_map(|request| {
        instantiate_core(
            &request.source,
            &request.access,
            trace,
            timer.as_ref(),
            plan.interrupts
                .machine_external
                .map(|id| dmas[&id].interrupt()),
            driver.as_ref(),
            boot.zip(boot_stats.as_ref()),
        )
    });
    let console = RefCell::new(Vec::new());
    let mut machine = memory::System::new(plan.port_order.clone())?
        .with_response_latency(crate::clock::Tick(plan.response_latency))
        .with_network(plan.network.clone())
        .with_drain_budget(drain_events)
        .with_trace(trace);
    if let Some(stats) = &boot_stats {
        machine = machine.with_boot_stats(stats.clone());
    }
    for (port, (name, cfg)) in &plan.caches {
        let offers = plan.cache_offer_limits[port];
        machine.add_cache(*port, name.clone(), cfg.clone(), offers)?;
    }
    for mount in &plan.routes {
        let mounted = match &mount.target {
            MountTarget::VirtioBlock { source } => {
                let boot = boot.expect("P6 boot");
                let irq = platform
                    .as_ref()
                    .unwrap()
                    .plic_input(plan.interrupts.plic[source]);
                let device = crate::devices::virtio::Mmio::new(
                    boot.disk.as_ref().unwrap().clone(),
                    irq,
                    boot.pio_latency,
                    boot.platform.ram.clone(),
                )?;
                memory::FixedTarget::new(&[1], device).and_then(|target| {
                    machine.mount(memory::MemoryMount::device(
                        PhysicalAddress(mount.range.start),
                        (mount.range.end - mount.range.start) as usize,
                        target,
                    ))
                })
            }
            MountTarget::PlatformDevice { device } => memory::FixedTarget::new(
                &[1],
                platform.as_ref().expect("platform device plan").target(
                    *device,
                    boot.expect("platform device plan").pio_latency,
                    &console,
                ),
            )
            .and_then(|target| {
                machine.mount(memory::MemoryMount::device(
                    PhysicalAddress(mount.range.start),
                    (mount.range.end - mount.range.start) as usize,
                    target,
                ))
            }),
            MountTarget::Timer { base, latency, .. } => memory::FixedTarget::new(
                &[1],
                crate::timer::Mmio {
                    timer: timer.as_ref().expect("validated timer").clone(),
                    latency: *latency,
                },
            )
            .and_then(|target| {
                machine.mount(memory::MemoryMount::device(
                    PhysicalAddress(*base),
                    16,
                    target,
                ))
            }),
            MountTarget::Memory(config) => machine.mount(config.clone()),
            MountTarget::Dma { source, latency } => {
                if let Some(&irq) = plan.interrupts.plic.get(source) {
                    dmas[source].connect_plic(platform.as_ref().expect("P6 PLIC").plic_input(irq));
                }
                memory::FixedTarget::new(&[1], dmas[source].mmio(*source, *latency)).and_then(
                    |target| {
                        machine.mount(memory::MemoryMount::device(
                            PhysicalAddress(mount.range.start),
                            crate::devices::dma::Register::SPAN,
                            target,
                        ))
                    },
                )
            }
            MountTarget::Console {
                base,
                size,
                latency,
            } => memory::FixedTarget::new(
                &[1],
                crate::console::SimpleUart {
                    latency: *latency,
                    output: &console,
                },
            )
            .and_then(|target| {
                machine.mount(memory::MemoryMount::device(
                    PhysicalAddress(*base),
                    *size,
                    target,
                ))
            }),
        };
        mounted.map_err(Into::into).with_context(|_| EngineSnafu {
            location: mount.label.clone(),
        })?;
        machine.name_target(mount.range.start, &mount.label);
    }
    let names = plan
        .sources
        .iter()
        .flat_map(|req| {
            std::iter::once(req.id)
                .chain(req.data_port)
                .map(|id| (id, req.name.as_str()))
        })
        .chain(
            plan.caches
                .iter()
                .map(|(id, (name, _))| (*id, name.as_str())),
        )
        .collect::<BTreeMap<_, _>>();
    let mut core_source = cpu.as_deref_mut();
    for req in &plan.sources {
        let registration = match &req.source {
            Source::Traffic {
                operations,
                priority,
            } => {
                let first_at = operations.iter().map(|op| op.at).min().unwrap_or(0);
                machine.add_source(
                    req.id,
                    first_at,
                    SourcePorts {
                        source: Traffic {
                            operations: operations.clone(),
                            priority: *priority,
                        },
                        split: req.data_port.is_some(),
                    },
                )
            }
            Source::Dma(_) => machine.add_source(req.id, 0, dmas[&req.id].source()),
            Source::Core(config) => {
                let Core { image, cycle, .. } = config.as_ref();
                machine.name_cpu(&req.name);
                for segment in &image.segments {
                    // RAM starts zeroed and validated ELF segments are disjoint.
                    machine
                        .load_ram(segment.address, &segment.data)
                        .map_err(Into::into)
                        .with_context(|_| EngineSnafu {
                            location: req.label.clone(),
                        })?;
                }
                machine
                    .add_cpu_source(
                        req.id,
                        0,
                        SourcePorts {
                            source: core_source.take().unwrap(),
                            split: req.data_port.is_some(),
                        },
                    )
                    .and_then(|()| {
                        if let Some(port) = req.data_port {
                            machine.bind_output(req.id, 1, port)?;
                            machine.set_input_clock(req.id, *cycle)?;
                        }
                        Ok(())
                    })
            }
        };
        registration
            .map_err(Into::into)
            .with_context(|_| EngineSnafu {
                location: req.label.clone(),
            })?;
    }
    if let Some(timer) = &timer {
        timer.borrow_mut().reset_wall_clock();
    }
    let result = machine
        .run_controlled(limits, restored, pause)
        .map_err(Into::into)
        .context(EngineSnafu {
            location: "event queue",
        })?;
    if let Some(platform) = &platform {
        platform.flush_console(result.tick, &console)?;
    }
    let core = cpu.as_deref().map(CoreModel::report).unwrap_or_default();
    if let Some(error) = core.observation_error {
        return Err(error.to_owned().into());
    }
    let difftest = if let Some(driver) = driver {
        let exit = match result.stop {
            memory::StopReason::Exit(code) => Some(core.exit.unwrap_or(crate::experiment::Exit {
                code,
                failed: false,
            })),
            _ => None,
        };
        let instruction_limit = core.instruction_limit;
        let compared = if instruction_limit {
            driver.borrow_mut().finish_instruction_limit()
        } else {
            driver.borrow_mut().finish(exit)
        };
        Some(compared.map_err(|error| {
            RunError::from(format!(
                "{error}; DUT stop={:?}, fault={:?}",
                result.stop, core.fault
            ))
        })?)
    } else {
        None
    };
    encode(
        &result,
        &names,
        &core,
        console.into_inner(),
        trace,
        Diagnostics {
            difftest,
            boot: boot_stats.map(|b| {
                let mut report = b.finish(result.measurement_end, &result.layers);
                if !matches!(result.stop, memory::StopReason::Exit(0)) {
                    report.stopped_hart = core.hart;
                }
                report
            }),
            initramfs: boot.and_then(|b| b.archive.clone()),
        },
    )
}

#[derive(Serialize)]
struct Diagnostics {
    difftest: Option<crate::difftest::Statistics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    boot: Option<crate::boot_stats::BootReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    initramfs: Option<std::ops::Range<u64>>,
}

fn encode(
    result: &memory::RunResult,
    names: &BTreeMap<usize, &str>,
    core: &CoreReport,
    console: Vec<crate::console::Byte>,
    trace: bool,
    diagnostics: Diagnostics,
) -> Result<String, RunError> {
    let commits = core.commits;
    let stats = Stats {
        events: result.events,
        committed: core.committed,
        timer_interrupts: core.timer_interrupts,
        transactions: result.stats,
    };
    let mut records: Vec<_> = result.transactions.iter().collect();
    records.sort_by_key(|tx| (tx.delivery_order.is_none(), tx.delivery_order));
    let encode = |tx| {
        let tx: &memory::Transaction = tx;
        let (kind, size_bytes) = match &tx.request.operation {
            memory::Operation::Fetch { size } => (AccessKind::Fetch, *size),
            memory::Operation::Read { size } => (AccessKind::Read, *size),
            memory::Operation::PageTableRead => (AccessKind::PageTableRead, 8),
            memory::Operation::Write { data } => (AccessKind::Write, data.len()),
            memory::Operation::Atomic { width, .. } => (AccessKind::Atomic, width.bytes()),
            memory::Operation::CompareExchange { .. } => (AccessKind::Atomic, 8),
        };
        let (data, fault) = match &tx.result {
            Some(memory::ResponseResult::ReadData(bytes)) => (Some(bytes.as_slice()), None),
            Some(memory::ResponseResult::Fault(fault)) => (None, Some(*fault)),
            _ => (None, None),
        };
        Transaction {
            parent_id: tx.parent_id,
            merged_into: tx.merged_into.map(|(source, id)| (names[&source], id)),
            parent_source: tx.parent_source.map(|id| names[&id]),
            withdrawn_at: tx.withdrawn_at,
            id: tx.request.id,
            source: names[&tx.request.source],
            addr: tx.request.address.0,
            kind,
            size_bytes,
            state: tx.state(),
            arrived_at: tx.arrived_at,
            attempts: &tx.attempts,
            retries: &tx.retries,
            accepted_at: tx.accepted_at,
            completed_at: tx.completed_at,
            delivered_at: tx.delivered_at,
            data,
            fault,
        }
    };
    let transactions = records.into_iter().map(encode).collect();
    let cache_transfers = result.cache_transfers.iter().map(encode).collect();
    let (stop_reason, exit_code, fault) = match &result.stop {
        memory::StopReason::SimulationError => (Stop::SimulationError, None, None),
        memory::StopReason::Idle => (Stop::Idle, None, None),
        memory::StopReason::Exit(code) => {
            let failed = core.exit.is_some_and(|exit| exit.failed);
            (
                if failed { Stop::Fail } else { Stop::Exit },
                Some(*code),
                None,
            )
        }
        memory::StopReason::EventLimit => (Stop::EventLimit, None, None),
        memory::StopReason::TickLimit => (Stop::TickLimit, None, None),
        memory::StopReason::SourceStopped { .. } if core.instruction_limit => {
            (Stop::InstructionLimit, None, None)
        }
        memory::StopReason::SourceStopped { source, reason } => {
            let Some(details) = core.fault else {
                return Err(format!("{}: {reason}", names[source]).into());
            };
            (
                Stop::Fault,
                None,
                Some(Fault {
                    reason: &details.reason,
                    pc: Some(details.pc),
                    addr: details.addr,
                }),
            )
        }
    };
    serde_json::to_string(&Report {
        diagnostics,
        failure: result.failure.as_ref(),
        layers: &result.layers,
        region_layers: &result.region_layers,
        measurement_end: result.measurement_end,
        drain_complete: result.drain_complete,
        outstanding: result.outstanding,
        caches: &result.caches,
        observations: &result.observations,
        interconnects: &result.interconnects,
        stop_reason,
        final_tick: result.tick,
        exit_code,
        fault,
        transactions,
        cache_transfers,
        commits: if trace { commits } else { &[] },
        stats,
        console,
        regions: core.regions,
    })
    .context(EncodeSnafu)
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum AccessKind {
    Fetch,
    Read,
    PageTableRead,
    Write,
    Atomic,
}
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Stop {
    SimulationError,
    Idle,
    Exit,
    EventLimit,
    TickLimit,
    InstructionLimit,
    Fault,
    Fail,
}
#[derive(Serialize)]
struct Fault<'a> {
    reason: &'a str,
    pc: Option<u64>,
    addr: Option<u64>,
}
#[derive(Serialize)]
struct Report<'a> {
    #[serde(flatten)]
    diagnostics: Diagnostics,
    failure: Option<&'a memory::RunFailure>,
    layers: &'a memory::Layers,
    region_layers: &'a [memory::Layers],
    measurement_end: u64,
    drain_complete: bool,
    outstanding: usize,
    caches: &'a BTreeMap<String, memory::cache::CacheStats>,
    observations: &'a memory::Observations,
    interconnects: &'a BTreeMap<String, memory::InterconnectStats>,
    stop_reason: Stop,
    final_tick: u64,
    exit_code: Option<u64>,
    fault: Option<Fault<'a>>,
    transactions: Vec<Transaction<'a>>,
    cache_transfers: Vec<Transaction<'a>>,
    commits: &'a [crate::cpu::Commit],
    stats: Stats,
    console: Vec<crate::console::Byte>,
    regions: &'a [crate::experiment::Region],
}

fn start_reference(
    plan: &Plan,
) -> Result<Option<std::rc::Rc<RefCell<crate::difftest::Driver>>>, RunError> {
    let Some((image, config, machine_mode, sv39)) =
        plan.sources.iter().find_map(|source| match &source.source {
            Source::Core(core) => core
                .difftest
                .as_ref()
                .map(|config| (&core.image, config, core.machine_mode, core.sv39.is_some())),
            _ => None,
        })
    else {
        return Ok(None);
    };
    if plan.sources.len() != 1 {
        return Err("difftest requires one core and no other RAM writers"
            .to_string()
            .into());
    }
    let mut ram = None;
    let mut platform = crate::difftest::Platform {
        machine_mode,
        sv39,
        ..Default::default()
    };
    for mount in &plan.routes {
        match &mount.target {
            MountTarget::PlatformDevice { .. }
            | MountTarget::VirtioBlock { .. }
            | MountTarget::Dma { .. } => {
                return Err("Spike adapter does not expose the configured MMIO platform"
                    .to_string()
                    .into());
            }
            MountTarget::Timer { base, .. } => platform.timers.push(*base),
            MountTarget::Console { base, .. } => platform.console.push(*base),
            MountTarget::Memory(config) => {
                if mount.target.kind() == memory::MemoryKind::Ram {
                    if ram.replace(mount.range.clone()).is_some() {
                        return Err("difftest currently requires a single contiguous RAM"
                            .to_string()
                            .into());
                    }
                } else if let memory::MemoryConfig::Route(memory::Route {
                    base,
                    target: memory::Target::ExitMmio { width, .. },
                }) = config
                {
                    platform.exit.push((*base, *width));
                }
            }
        }
    }
    let driver = crate::difftest::Driver::start(
        config.clone(),
        ram.ok_or_else(|| RunError::from("difftest needs RAM".to_string()))?,
        image,
        platform,
    )?;
    Ok(Some(std::rc::Rc::new(RefCell::new(driver))))
}

#[cfg(test)]
mod tests;

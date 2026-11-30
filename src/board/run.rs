use super::graph::{MountTarget, Plan, Scheduled, Source};
use super::{EncodeSnafu, EngineSnafu, RunError};
use crate::{
    cpu::{BlockingCore, CoreModel, CoreReport},
    memory,
};
use serde::Serialize;
use snafu::ResultExt;
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
};

type DeliveryLog = RefCell<Vec<(usize, u64)>>;

struct Observe<'a, S> {
    source: S,
    deliveries: Option<&'a DeliveryLog>,
    split: bool,
}

impl<S: memory::Source> memory::Source for Observe<'_, S> {
    fn take_roi_boundary(&mut self) -> Option<(bool, crate::memory::Counters)> {
        self.source.take_roi_boundary()
    }
    fn cpu_counters(&self, at: u64) -> memory::Counters {
        self.source.cpu_counters(at)
    }

    fn defer_exit(&mut self, code: u64) -> bool {
        self.source.defer_exit(code)
    }

    fn output(&self, operation: &memory::Operation) -> usize {
        usize::from(self.split && !matches!(operation, memory::Operation::Fetch { .. }))
    }

    fn on_event(&mut self, at: u64, event: memory::SourceEvent) -> Vec<memory::SourceAction> {
        if let (Some(log), memory::SourceEvent::Response(response)) = (self.deliveries, &event) {
            log.borrow_mut().push((response.source, response.id));
        }
        self.source.on_event(at, event)
    }
}

struct Traffic(Vec<Scheduled>);

impl memory::Source for Traffic {
    fn on_event(&mut self, _: u64, event: memory::SourceEvent) -> Vec<memory::SourceAction> {
        match event {
            memory::SourceEvent::Wake => self
                .0
                .drain(..)
                .map(|op| memory::SourceAction::Send {
                    at: op.at,
                    id: op.id,
                    address: op.address,
                    operation: op.operation,
                })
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
    id: u64,
    source: &'a str,
    addr: u64,
    kind: AccessKind,
    size_bytes: usize,
    accepted_at: u64,
    completed_at: u64,
    data: Option<&'a [u8]>,
    fault: Option<memory::Fault>,
}

fn instantiate_core(
    source: &Source,
    trace: bool,
    timer: Option<&crate::timer::Line>,
    reference: Option<&std::rc::Rc<RefCell<crate::difftest::Driver>>>,
) -> Option<Box<dyn CoreModel>> {
    let Source::Core {
        image,
        stack_pointer,
        cycle,
        experiment,
        machine_mode,
        five_stage,
        ..
    } = source
    else {
        return None;
    };
    let mut core = BlockingCore::new(image.entry, *stack_pointer, *cycle)
        .with_trace(trace)
        .with_machine_mode(*machine_mode);
    if let Some(timer) = timer {
        core = core.with_timer(timer.clone());
    }
    if let Some(config) = experiment {
        core = core.with_experiment(
            crate::experiment::Experiment::new(*config).expect("validated config"),
        );
    }
    if let Some(reference) = reference {
        core = core.with_observer(crate::observation::Shared(reference.clone()));
    }
    if *five_stage {
        Some(Box::new(crate::cpu::FiveStageCore::new(core)))
    } else {
        Some(Box::new(core))
    }
}

pub(super) fn run(
    plan: &Plan,
    events: u64,
    ticks: u64,
    trace: bool,
    drain_events: u64,
) -> Result<String, RunError> {
    let driver = start_reference(plan)?;
    let timer = plan.routes.iter().find_map(|mount| match mount.target {
        MountTarget::Timer { clock, .. } => Some(std::rc::Rc::new(RefCell::new(clock.build()))),
        _ => None,
    });
    let mut cpu = plan.sources.iter().find_map(|request| {
        instantiate_core(&request.source, trace, timer.as_ref(), driver.as_ref())
    });
    let deliveries = DeliveryLog::default();
    let console = RefCell::new(Vec::new());
    let mut machine = memory::System::new(plan.port_order.clone())?
        .with_response_latency(crate::clock::Tick(plan.response_latency))
        .with_network(plan.network.clone())
        .with_drain_budget(drain_events)
        .with_trace(trace);
    for (port, (name, cfg)) in &plan.caches {
        let owner = plan
            .sources
            .iter()
            .find(|s| s.id == *port || s.data_port == Some(*port))
            .expect("validated cache owner");
        let offers = match &owner.source {
            Source::Traffic(ops) => ops.len(),
            Source::Core { .. } => 1,
        };
        machine.add_cache(*port, name.clone(), cfg.clone(), offers)?;
    }
    for mount in &plan.routes {
        let mounted = match mount.target {
            MountTarget::Timer { base, latency, .. } => machine.add_target(
                base,
                16,
                &[1],
                crate::timer::Mmio {
                    timer: timer.as_ref().expect("validated timer").clone(),
                    latency,
                },
            ),
            MountTarget::Memory(route) => machine.add_route(route),
            MountTarget::Console {
                base,
                size,
                latency,
            } => machine.add_target(
                base,
                size,
                &[1],
                crate::console::SimpleUart {
                    latency,
                    output: &console,
                },
            ),
        };
        mounted.map_err(Into::into).with_context(|_| EngineSnafu {
            location: mount.label.clone(),
        })?;
        let base = match mount.target {
            MountTarget::Memory(route) => route.base,
            MountTarget::Console { base, .. } | MountTarget::Timer { base, .. } => base,
        };
        machine.name_target(base, &mount.label);
    }
    let names = plan
        .sources
        .iter()
        .flat_map(|req| {
            std::iter::once(req.id)
                .chain(req.data_port)
                .map(|id| (id, req.name.as_str()))
        })
        .collect::<BTreeMap<_, _>>();
    let mut core_source = cpu.as_deref_mut();
    for req in &plan.sources {
        let registration = match &req.source {
            Source::Traffic(operations) => {
                let first_at = operations.iter().map(|op| op.at).min().unwrap_or(0);
                machine.add_source(
                    req.id,
                    first_at,
                    Observe {
                        source: Traffic(operations.clone()),
                        deliveries: trace.then_some(&deliveries),
                        split: req.data_port.is_some(),
                    },
                )
            }
            Source::Core { image, cycle, .. } => {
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
                    .add_source(
                        req.id,
                        0,
                        Observe {
                            source: core_source.take().unwrap(),
                            deliveries: trace.then_some(&deliveries),
                            split: req.data_port.is_some(),
                        },
                    )
                    .and_then(|()| {
                        if let Some(port) = req.data_port {
                            machine.bind_output(req.id, 1, port)?;
                            let clock = crate::clock::CpuClock::new(crate::clock::Tick(*cycle))
                                .expect("validated period");
                            machine.set_input_clock(req.id, clock)?;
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
        .run(memory::RunLimits { events, ticks })
        .map_err(Into::into)
        .context(EngineSnafu {
            location: "event queue",
        })?;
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
        deliveries.into_inner(),
        &names,
        &core,
        console.into_inner(),
        trace,
        difftest,
    )
}

fn encode(
    result: &memory::RunResult,
    deliveries: Vec<(usize, u64)>,
    names: &BTreeMap<usize, &str>,
    core: &CoreReport,
    console: Vec<crate::console::Byte>,
    trace: bool,
    difftest: Option<crate::difftest::Statistics>,
) -> Result<String, RunError> {
    let commits = core.commits;
    let stats = Stats {
        events: result.events,
        committed: core.committed,
        timer_interrupts: core.timer_interrupts,
        transactions: result.stats,
    };
    let mut responses = BTreeMap::<_, VecDeque<_>>::new();
    for tx in &result.transactions {
        let (kind, size_bytes) = match &tx.request.operation {
            memory::Operation::Fetch { size } => (AccessKind::Fetch, *size),
            memory::Operation::Read { size } => (AccessKind::Read, *size),
            memory::Operation::Write { data } => (AccessKind::Write, data.len()),
        };
        let (Some(accepted_at), Some(completed_at), Some(response)) =
            (tx.accepted_at, tx.completed_at, tx.result.as_ref())
        else {
            continue;
        };
        let (data, fault) = match response {
            memory::ResponseResult::ReadData(bytes) => (Some(bytes.as_slice()), None),
            memory::ResponseResult::WriteAck => (None, None),
            memory::ResponseResult::Fault(fault) => (None, Some(*fault)),
        };
        let id = tx.request.id;
        let source = tx.request.source;
        if trace {
            responses
                .entry((source, id))
                .or_default()
                .push_back(Transaction {
                    id,
                    source: names[&source],
                    addr: tx.request.address,
                    kind,
                    size_bytes,
                    accepted_at,
                    completed_at,
                    data,
                    fault,
                });
        }
    }
    // A completed operation can still be awaiting its response when the budget expires.
    let transactions = deliveries
        .into_iter()
        .filter(|_| trace)
        .map(|key| {
            responses
                .get_mut(&key)
                .and_then(VecDeque::pop_front)
                .ok_or_else(|| {
                    format!(
                        "{}.requests: response {} has no completed transaction",
                        names[&key.0], key.1
                    )
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (stop_reason, exit_code, fault) = match &result.stop {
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
        commits: if trace { commits } else { &[] },
        stats,
        console,
        difftest,
        regions: core.regions,
    })
    .context(EncodeSnafu)
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum AccessKind {
    Fetch,
    Read,
    Write,
}
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Stop {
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
    commits: &'a [crate::cpu::Commit],
    stats: Stats,
    console: Vec<crate::console::Byte>,
    regions: &'a [crate::experiment::Region],
    difftest: Option<crate::difftest::Statistics>,
}

fn start_reference(
    plan: &Plan,
) -> Result<Option<std::rc::Rc<RefCell<crate::difftest::Driver>>>, RunError> {
    let Some((image, config, machine_mode)) =
        plan.sources.iter().find_map(|source| match &source.source {
            Source::Core {
                image,
                difftest: Some(config),
                machine_mode,
                ..
            } => Some((image, config, *machine_mode)),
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
        ..Default::default()
    };
    for mount in &plan.routes {
        match mount.target {
            MountTarget::Timer { base, .. } => platform.timers.push(base),
            MountTarget::Console { base, .. } => platform.console.push(base),
            MountTarget::Memory(memory::Route { base, target }) => match target {
                memory::Target::FixedRam { size_bytes, .. }
                | memory::Target::BankedRam { size_bytes, .. } => {
                    if ram.replace(base..base + size_bytes as u64).is_some() {
                        return Err("difftest currently requires a single contiguous RAM"
                            .to_string()
                            .into());
                    }
                }
                memory::Target::ExitMmio { width, .. } => platform.exit.push((base, width)),
            },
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

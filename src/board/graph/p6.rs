use super::*;
use crate::{
    board::p6::{Boot, Memory},
    cpu::PipelineConfig,
    machine::Sv39Config,
};

impl Graph {
    pub(in crate::board) fn p6(boot: &Boot, pipeline: PipelineConfig, sv39: Sv39Config) -> Self {
        let memory = &super::super::performance::MEMORY;
        let mut nodes = vec![Node {
            name: "cpu".into(),
            model: Model::Core {
                five_stage: true,
                pipeline_config: pipeline,
                elf: Vec::new(),
                stack_pointer: 0,
                cycle: boot.cpu_period.get(),
                experiment: None,
                stack_bytes: 0,
                difftest: None,
                machine_mode: true,
                sv39: Some(sv39),
            },
        }];
        let ranges: Vec<_> = std::iter::once(&boot.platform.ram)
            .chain(boot.platform.devices.iter().map(|(_, span)| span))
            .map(|span| Window {
                start: span.start,
                size_bytes: span.end - span.start,
            })
            .collect();
        nodes.push(Node {
            name: "bus".into(),
            model: Model::Interconnect {
                bandwidth: Some(memory.bus_bandwidth),
                inputs: 2,
                ranges,
                priority: vec![0, 1],
                response_latency: 0,
                capacity: Some(memory.interconnect_capacity),
                forward_latency: 0,
            },
        });
        let size_bytes = boot.platform.ram.end - boot.platform.ram.start;
        nodes.push(Node {
            name: "ram".into(),
            model: match boot.memory {
                Memory::Fixed { latency } => Model::FixedRam {
                    bandwidth: Some(memory.ram_bandwidth),
                    issue_interval: memory.ram_issue_interval,
                    size_bytes,
                    latency: latency.get(),
                    capacity: memory.ram_capacity,
                },
                #[cfg(feature = "ramulator")]
                Memory::Ramulator { preset } => Model::Ramulator {
                    size_bytes,
                    ticks_per_second: memory.ticks_per_second.get(),
                    preset,
                },
                Memory::NativeDram { controller } => Model::NativeDram {
                    size_bytes,
                    ticks_per_second: memory.ticks_per_second.get(),
                    controller,
                },
            },
        });
        for (device, _) in &boot.platform.devices {
            nodes.push(Node {
                name: format!("{device:?}").to_ascii_lowercase(),
                model: Model::PlatformDevice { device: *device },
            });
        }
        let device_end = nodes.len() as u64;
        for (name, mut config, read_only) in [
            ("icache", memory.l1.clone(), true),
            ("dcache", memory.l1.clone(), false),
            ("l2", memory.l2.clone(), false),
        ] {
            config.start = boot.platform.ram.start;
            config.size_bytes = boot.platform.ram.end - boot.platform.ram.start;
            config.read_only = read_only;
            nodes.push(Node {
                name: name.into(),
                model: Model::Cache { config },
            });
        }
        nodes.push(Node {
            name: "memory_bus".into(),
            model: Model::Interconnect {
                bandwidth: Some(memory.memory_bus_bandwidth),
                inputs: 1,
                ranges: vec![Window {
                    start: boot.platform.ram.start,
                    size_bytes,
                }],
                priority: vec![0],
                response_latency: 0,
                capacity: Some(memory.interconnect_capacity),
                forward_latency: 0,
            },
        });
        let edge = |source, output, target, input| Connection {
            source: Endpoint {
                graph_id: 1,
                node: source,
                port: output,
            },
            target: Endpoint {
                graph_id: 1,
                node: target,
                port: input,
            },
        };
        let icache = device_end;
        let dcache = icache + 1;
        let l2 = dcache + 1;
        let memory_bus = l2 + 1;
        let mut connections = vec![
            edge(0, 0, icache, 0),
            edge(0, 1, dcache, 0),
            edge(icache, 0, 1, 0),
            edge(dcache, 0, 1, 1),
            edge(1, 0, l2, 0),
            edge(l2, 0, memory_bus, 0),
            edge(memory_bus, 0, 2, 0),
        ];
        connections.extend((3..device_end).map(|id| edge(1, id - 2, id, 0)));
        Self {
            graph_id: 1,
            nodes,
            connections,
            interrupt_connections: Vec::new(),
        }
    }
}

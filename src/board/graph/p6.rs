use super::*;
use crate::{board::p6::Boot, cpu::PipelineConfig, machine::Sv39Config};

impl Graph {
    pub(in crate::board) fn p6(boot: &Boot, pipeline: PipelineConfig, sv39: Sv39Config) -> Self {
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
                bandwidth: None,
                inputs: 2,
                ranges,
                priority: vec![0, 1],
                response_latency: 0,
                capacity: None,
                forward_latency: 0,
            },
        });
        nodes.push(Node {
            name: "ram".into(),
            model: Model::FixedRam {
                bandwidth: None,
                issue_interval: 0,
                size_bytes: boot.platform.ram.end - boot.platform.ram.start,
                latency: boot.ram_latency.get(),
                capacity: 2,
            },
        });
        for (device, _) in &boot.platform.devices {
            nodes.push(Node {
                name: format!("{device:?}").to_ascii_lowercase(),
                model: Model::PlatformDevice { device: *device },
            });
        }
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
        let mut connections = vec![edge(0, 0, 1, 0), edge(0, 1, 1, 1)];
        connections.extend((2..nodes.len() as u64).map(|id| edge(1, id - 2, id, 0)));
        Self {
            graph_id: 1,
            nodes,
            connections,
            interrupt_connections: Vec::new(),
        }
    }
}

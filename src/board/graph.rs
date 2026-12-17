use super::{ConfigError, ContextSnafu, DecodeSnafu, ImageSnafu};
use crate::{devices::dma::engine::MAX_TRANSFER_BYTES, elf, memory};
use memory::fabric::Receiver;
use serde::Deserialize;
use serde_json::value::Value;
use snafu::ResultExt;
use std::{collections::BTreeMap, ops::Range};

pub(super) struct Graph {
    graph_id: u64,
    nodes: Vec<Node>,
    connections: Vec<Connection>,
    interrupt_connections: Vec<Connection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGraph {
    graph_id: u64,
    nodes: Vec<Value>,
    connections: Vec<Value>,
    #[serde(default)]
    interrupt_connections: Vec<Connection>,
}

struct Node {
    name: String,
    model: Model,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Model {
    #[serde(alias = "l1")]
    Cache {
        config: memory::cache::Config,
    },
    Traffic {
        operations: Vec<Value>,
        #[serde(default)]
        priority: u8,
    },
    Core {
        #[serde(default)]
        five_stage: bool,
        #[serde(
            default,
            skip_serializing_if = "crate::cpu::PipelineConfig::is_reference"
        )]
        pipeline_config: crate::cpu::PipelineConfig,
        #[serde(skip_serializing)]
        elf: Vec<u8>,
        stack_pointer: u64,
        cycle: u64,
        #[serde(default)]
        experiment: Option<crate::experiment::Config>,
        #[serde(default = "default_stack")]
        stack_bytes: u64,
        #[serde(default)]
        difftest: Option<crate::difftest::Config>,
        #[serde(default)]
        machine_mode: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sv39: Option<crate::machine::Sv39Config>,
    },
    #[serde(skip_deserializing)]
    VirtioBlock,
    #[serde(skip_deserializing)]
    PlatformDevice {
        device: crate::devices::Kind,
    },
    FixedRam {
        #[serde(default)]
        bandwidth: Option<memory::bandwidth::Bandwidth>,
        #[serde(default)]
        issue_interval: u64,
        size_bytes: u64,
        latency: u64,
        capacity: u64,
    },
    #[cfg(feature = "ramulator")]
    Ramulator {
        size_bytes: u64,
        ticks_per_second: u64,
        preset: memory::ramulator::RamulatorPreset,
    },
    NativeDram {
        size_bytes: u64,
        ticks_per_second: u64,
        #[serde(default)]
        controller: Option<memory::dram::ControllerSettings>,
        #[serde(default)]
        preset: memory::dram::Preset,
        #[serde(default = "default_ranks_per_channel")]
        ranks_per_channel: u32,
        #[serde(default = "default_channels")]
        channels: u32,
        #[serde(default)]
        page_policy: Option<memory::dram::PagePolicy>,
        #[serde(default)]
        max_accesses_per_row: Option<u32>,
        #[serde(default)]
        address_mapping: memory::dram::AddressMapping,
        #[serde(default)]
        enable_dram_powerdown: bool,
        #[serde(default = "default_qos_priorities")]
        qos_priorities: u32,
        #[serde(default)]
        qos_policy: BoardQosPolicy,
    },
    DualBankRam {
        size_bytes: u64,
        latency: u64,
        bank_bytes: u64,
    },
    MemoryMover {
        addr: u64,
        latency: std::num::NonZeroU64,
        shared: Window,
        window: std::num::NonZeroUsize,
    },
    Exit {
        addr: u64,
        width_bytes: u64,
    },
    SimpleUart {
        addr: u64,
        size_bytes: u64,
        latency: u64,
    },
    MachineTimer {
        addr: u64,
        clock: crate::timer::ClockConfig,
        latency: u64,
    },
    Interconnect {
        #[serde(default)]
        bandwidth: Option<memory::bandwidth::Bandwidth>,
        inputs: u64,
        ranges: Vec<Window>,
        priority: Vec<u64>,
        #[serde(default)]
        response_latency: u64,
        #[serde(default)]
        capacity: Option<usize>,
        #[serde(default)]
        forward_latency: u64,
    },
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Window {
    start: u64,
    size_bytes: u64,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Read { at: u64, addr: u64, size_bytes: u64 },
    Write { at: u64, addr: u64, data: Vec<u8> },
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BoardQosPolicy {
    #[default]
    RequestPriority,
    FixedPriority {
        default_priority: u8,
        requestor_priorities: Vec<(String, u8)>,
    },
    ProportionalFair {
        weight: f64,
        requestor_scores: Vec<(String, f64)>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connection {
    source: Endpoint,
    target: Endpoint,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    graph_id: u64,
    node: u64,
    port: u64,
}

#[derive(Clone, Copy)]
enum Side {
    Input,
    Output,
}

type Port = (usize, u64);

#[derive(Default)]
pub(super) struct Interrupts {
    pub machine_external: Option<usize>,
    pub plic: BTreeMap<usize, u32>,
}

pub(super) struct Plan {
    pub caches: BTreeMap<usize, (String, memory::cache::Config)>,
    pub sources: Vec<Requestor>,
    pub port_order: Vec<usize>,
    pub cache_offer_limits: BTreeMap<usize, usize>,
    pub response_latency: u64,
    pub network: memory::fabric::Network,
    pub routes: Vec<Mount>,
    pub interrupts: Interrupts,
}

pub(super) struct Requestor {
    pub id: usize,
    pub name: String,
    pub label: String,
    pub source: Source,
    pub data_port: Option<usize>,
    pub access: std::sync::Arc<memory::access::PortAccess>,
}

pub(super) enum Source {
    Traffic {
        operations: Vec<Scheduled>,
        priority: u8,
    },
    Dma(crate::devices::dma::Config),
    Core(Box<Core>),
}

pub(super) struct Core {
    pub five_stage: bool,
    pub pipeline_config: crate::cpu::PipelineConfig,
    pub image: elf::Image,
    pub stack_pointer: u64,
    pub cycle: crate::clock::CpuClock,
    pub experiment: Option<crate::experiment::Config>,
    pub difftest: Option<crate::difftest::Config>,
    pub machine_mode: bool,
    pub sv39: Option<crate::machine::Sv39Config>,
}

#[derive(Clone)]
pub(super) struct Scheduled {
    pub at: u64,
    pub id: u64,
    pub address: u64,
    pub operation: memory::Operation,
}

pub(super) struct Mount {
    pub target: MountTarget,
    pub label: String,
    pub(super) range: Range<u64>,
}

pub(super) enum MountTarget {
    VirtioBlock {
        source: usize,
    },
    PlatformDevice {
        device: crate::devices::Kind,
    },
    Timer {
        base: u64,
        clock: crate::timer::ClockConfig,
        latency: std::num::NonZeroU64,
    },
    Memory(memory::MemoryConfig),
    Dma {
        source: usize,
        latency: std::num::NonZeroU64,
    },
    Console {
        base: u64,
        size: usize,
        latency: std::num::NonZeroU64,
    },
}

impl MountTarget {
    pub(super) fn kind(&self) -> memory::MemoryKind {
        match self {
            Self::Memory(config) => config.kind(),
            Self::Dma { .. }
            | Self::VirtioBlock { .. }
            | Self::PlatformDevice { .. }
            | Self::Timer { .. }
            | Self::Console { .. } => memory::MemoryKind::Device,
        }
    }
}

fn default_stack() -> u64 {
    16
}

fn default_ranks_per_channel() -> u32 {
    1
}

fn default_qos_priorities() -> u32 {
    1
}

fn default_channels() -> u32 {
    1
}

impl Graph {
    pub fn parse(json: &str) -> Result<Self, ConfigError> {
        let RawGraph {
            graph_id,
            nodes,
            connections,
            interrupt_connections,
        } = serde_json::from_str(json).context(DecodeSnafu {
            location: "board graph",
        })?;
        if graph_id == 0 {
            return Err("graph_id must be positive".into());
        }
        let nodes = nodes
            .into_iter()
            .enumerate()
            .map(|(id, mut raw)| {
                let name = raw
                    .as_object_mut()
                    .and_then(|fields| fields.remove("name"))
                    .and_then(|value| serde_json::from_value::<String>(value).ok())
                    .ok_or_else(|| format!("nodes[{id}].name: expected a string"))?;
                let model = serde_json::from_value(raw).with_context(|_| DecodeSnafu {
                    location: format!("{name} (nodes[{id}])"),
                })?;
                Ok(Node { name, model })
            })
            .collect::<Result<Vec<_>, ConfigError>>()?;
        let connections = connections
            .into_iter()
            .enumerate()
            .map(|(i, raw)| {
                serde_json::from_value(raw).with_context(|_| DecodeSnafu {
                    location: format!("connections[{i}]"),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            graph_id,
            nodes,
            connections,
            interrupt_connections,
        })
    }

    fn endpoint(&self, endpoint: &Endpoint, side: Side) -> Result<Port, String> {
        let end = match side {
            Side::Input => "target",
            Side::Output => "source",
        };
        let id = usize::try_from(endpoint.node)
            .ok()
            .filter(|&id| id < self.nodes.len());
        if endpoint.graph_id != self.graph_id {
            let label = id.map_or_else(
                || format!("node {} port {}", endpoint.node, endpoint.port),
                |id| self.nodes[id].port(side, endpoint.port),
            );
            return Err(format!(
                "{end} {label} belongs to graph {}, expected graph {}",
                endpoint.graph_id, self.graph_id
            ));
        }
        let id = id.ok_or_else(|| {
            format!(
                "{end} node {} port {}: unknown instance",
                endpoint.node, endpoint.port
            )
        })?;
        let node = &self.nodes[id];
        if endpoint.port >= node.port_count(side) {
            let direction = match side {
                Side::Input => "input",
                Side::Output => "output",
            };
            return Err(format!(
                "{end} {}: invalid {direction} port {}",
                node.name, endpoint.port
            ));
        }
        Ok((id, endpoint.port))
    }

    pub fn identity(&self, snapshot: &str) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(Sha256::digest(snapshot));
        for node in &self.nodes {
            digest.update((node.name.len() as u64).to_le_bytes());
            digest.update(&node.name);
            if let Model::Core { elf, .. } = &node.model {
                digest.update(Sha256::digest(elf));
            }
        }
        digest.finalize().into()
    }

    pub fn snapshot(&self, plan: &Plan) -> Result<String, ConfigError> {
        let mut instances = BTreeMap::new();
        for node in &self.nodes {
            let mut model = serde_json::to_value(&node.model).context(DecodeSnafu {
                location: "configuration snapshot",
            })?;
            if let Model::Cache { config } = &node.model {
                model["replacement"] = "lru".into();
                model["capacity_bytes"] = config.capacity_bytes()?.into();
            }
            #[cfg(feature = "ramulator")]
            if let Model::Ramulator { preset, .. } = node.model {
                model["source_commit"] = memory::ramulator::RAMULATOR_SOURCE_COMMIT.into();
                model["backend_config"] =
                    serde_json::from_str(preset.config_json()).context(DecodeSnafu {
                        location: "Ramulator preset",
                    })?;
            }
            if matches!(node.model, Model::MemoryMover { .. }) {
                model["registers"] = serde_json::json!(crate::devices::dma::abi());
            }
            if let Model::NativeDram { .. } = &node.model {
                let label = node.port(Side::Input, 0);
                let mount = plan
                    .routes
                    .iter()
                    .find(|mount| mount.label == label)
                    .ok_or_else(|| {
                        ConfigError::from(format!("{}: missing native DRAM mount", node.name))
                    })?;
                let MountTarget::Memory(memory::MemoryConfig::NativeDram { config, settings }) =
                    &mount.target
                else {
                    return Err(format!("{}: native DRAM mount is unconfigured", node.name).into());
                };
                model["controller"] = serde_json::to_value(settings).context(DecodeSnafu {
                    location: "configuration snapshot",
                })?;
                model["device"] = serde_json::to_value(config.snapshot()).context(DecodeSnafu {
                    location: "configuration snapshot",
                })?;
            }
            if instances.insert(&node.name, model).is_some() {
                return Err(format!("duplicate instance name {}", node.name).into());
            }
        }
        let connections = |edges: &[Connection]| {
            let mut pairs = edges
                .iter()
                .map(|edge| {
                    let endpoint = |e: &Endpoint| (&self.nodes[e.node as usize].name, e.port);
                    (endpoint(&edge.source), endpoint(&edge.target))
                })
                .collect::<Vec<_>>();
            pairs.sort_unstable();
            pairs
                .into_iter()
                .map(|(source, target)| {
                    serde_json::json!({
                        "source": {"instance": source.0, "port": source.1},
                        "target": {"instance": target.0, "port": target.1}
                    })
                })
                .collect::<Vec<_>>()
        };
        let address_windows: BTreeMap<_, _> = plan.routes.iter().map(|route| {
            (&route.label, serde_json::json!({
                "start": route.range.start, "size_bytes": route.range.end - route.range.start
            }))
        }).collect();
        let mut port_names = BTreeMap::new();
        for source in &plan.sources {
            port_names.insert(source.id, source.label.clone());
            if let Some(port) = source.data_port {
                port_names.insert(port, self.nodes[source.id].port(Side::Output, 1));
            }
        }
        for (id, (name, _)) in &plan.caches {
            port_names.insert(*id, format!("{name}.requests"));
        }
        let port_order: Vec<_> = plan
            .port_order
            .iter()
            .map(|port| &port_names[port])
            .collect();
        Ok(serde_json::json!({
            "version": 1,
            "address_windows": address_windows,
            "port_order": port_order,
            "instances": instances,
            "connections": connections(&self.connections),
            "interrupt_connections": connections(&self.interrupt_connections)
        })
        .to_string())
    }

    pub fn plan(&self) -> Result<Plan, ConfigError> {
        self.plan_with_image(None)
    }

    pub(super) fn plan_with_image(
        &self,
        mut boot_image: Option<elf::Image>,
    ) -> Result<Plan, ConfigError> {
        let interrupts = self.check_interrupts()?;
        let mut outgoing = BTreeMap::new();
        let mut incoming = BTreeMap::new();
        for (i, edge) in self.connections.iter().enumerate() {
            let at = |message: String| ConfigError::Context {
                location: format!("connections[{i}]"),
                source: Box::new(message.into()),
            };
            let src = self.endpoint(&edge.source, Side::Output).map_err(at)?;
            let dst = self.endpoint(&edge.target, Side::Input).map_err(at)?;
            if outgoing.insert(src, dst).is_some() {
                return Err(at(format!(
                    "{} is already connected",
                    self.label(src, Side::Output)
                )));
            }
            if incoming.insert(dst, src).is_some() {
                return Err(at(format!(
                    "{} is already connected",
                    self.label(dst, Side::Input)
                )));
            }
        }

        let mut requestors = Vec::new();
        for (id, node) in self.nodes.iter().enumerate() {
            if let Model::Interconnect {
                inputs,
                ranges,
                priority,
                ..
            } = &node.model
            {
                node.check_router(*inputs, ranges, priority)?;
                if matches!(
                    node.model,
                    Model::Interconnect {
                        capacity: None,
                        forward_latency: 1..,
                        ..
                    }
                ) {
                    return Err(
                        "positive forward latency requires finite interconnect capacity".into(),
                    );
                }
            } else if node.is_requestor() {
                requestors.push(id);
            }
            for (side, edges) in [(Side::Output, &outgoing), (Side::Input, &incoming)] {
                for index in 0..node.port_count(side) {
                    if !edges.contains_key(&(id, index)) {
                        return Err(ConfigError::from(format!(
                            "{} is unconnected",
                            node.port(side, index)
                        )));
                    }
                }
            }
        }

        let mut caches = BTreeMap::new();
        for (id, node) in self.nodes.iter().enumerate() {
            if let Model::Cache { config } = &node.model {
                let src = incoming[&(id, 0)];
                if matches!(self.nodes[src.0].model, Model::Core { .. })
                    && (self.nodes[src.0].port_count(Side::Output) != 2
                        || config.read_only != (src.1 == 0))
                {
                    return Err(
                        "BlockingCore instruction and data caches must match their ports".into(),
                    );
                }
                config.validate()?;
                caches.insert(id, (node.name.clone(), config.clone()));
            }
        }
        let mut indegree = vec![0; self.nodes.len()];
        for &(node, _) in outgoing.values() {
            if self.nodes[node].forwards_requests() {
                indegree[node] += 1;
            }
        }
        let mut ready: Vec<_> = (0..self.nodes.len())
            .filter(|&id| indegree[id] == 0)
            .collect();
        let mut ordered = Vec::new();
        while let Some(id) = ready.pop() {
            ordered.push(id);
            for output in 0..self.nodes[id].port_count(Side::Output) {
                let next = outgoing[&(id, output)].0;
                if self.nodes[next].forwards_requests() {
                    indegree[next] -= 1;
                    if indegree[next] == 0 {
                        ready.push(next);
                    }
                }
            }
        }
        if ordered.len() != self.nodes.len() {
            return Err("interconnect or cache request cycle".into());
        }
        let routers: Vec<_> = ordered
            .iter()
            .copied()
            .filter(|&id| matches!(self.nodes[id].model, Model::Interconnect { .. }))
            .collect();
        let mut sender_limits = vec![0usize; self.nodes.len()];
        let mut cache_offer_limits = BTreeMap::new();
        for &id in &ordered {
            sender_limits[id] = match &self.nodes[id].model {
                Model::Core {
                    five_stage,
                    pipeline_config,
                    sv39,
                    ..
                } if *five_stage => pipeline_config.request_window(*sv39)?.get(),
                Model::Core { .. } => 1,
                Model::Traffic { operations, .. } => operations.len(),
                Model::MemoryMover { window, .. } => window.get(),
                Model::Cache { config } => {
                    cache_offer_limits.insert(id, sender_limits[incoming[&(id, 0)].0]);
                    config
                        .demand_slots
                        .min(sender_limits[incoming[&(id, 0)].0])
                        .checked_add(config.background_window()?.get())
                        .ok_or("cache request window overflow")?
                }
                Model::Interconnect {
                    capacity: Some(capacity),
                    ..
                } => *capacity,
                Model::Interconnect { inputs, .. } => (0..*inputs)
                    .map(|port| sender_limits[incoming[&(id, port)].0])
                    .try_fold(0usize, usize::checked_add)
                    .ok_or("combined request window exceeds addressable capacity")?,
                _ => 0,
            };
        }
        if routers.is_empty()
            && let [first, second, ..] = requestors.as_slice()
        {
            return Err(format!(
                "{} and {}: multiple requestors must connect through a shared router",
                self.label((*first, 0), Side::Output),
                self.label((*second, 0), Side::Output)
            )
            .into());
        }
        let mut routes = Vec::new();
        let mut mounted = BTreeMap::new();
        for (id, node) in self.nodes.iter().enumerate() {
            if node.forwards_requests() || node.port_count(Side::Input) == 0 {
                continue;
            }
            let mut upstream = incoming[&(id, 0)];
            while caches.contains_key(&upstream.0) {
                upstream = incoming[&(upstream.0, 0)];
            }
            let label = self.label(upstream, Side::Output);
            let window = match &self.nodes[upstream.0].model {
                Model::Interconnect { ranges, .. } => {
                    Some((&ranges[upstream.1 as usize], label.as_str()))
                }
                _ => None,
            };
            mounted.insert(id, routes.len());
            routes.push(node.mount(id, window, &self.nodes)?);
        }
        let mut physical: Vec<_> = routes.iter().map(|m| &m.range).collect();
        physical.sort_by_key(|r| r.start);
        if physical.windows(2).any(|w| w[0].end > w[1].start) {
            return Err("overlapping physical target windows".into());
        }
        let output_id = |(id, port): Port| if port == 0 { id } else { self.nodes.len() + id };
        let mut senders = requestors.clone();
        senders.extend(caches.keys().copied());
        senders.sort_by_key(|&id| &self.nodes[id].name);
        let mut port_order = Vec::new();
        let mut response_latency = 0;
        let mut network = memory::fabric::Network::default();
        let buffered = routers.iter().any(|&id| {
            matches!(
                self.nodes[id].model,
                Model::Interconnect {
                    capacity: Some(_),
                    ..
                } | Model::Interconnect {
                    bandwidth: Some(_),
                    ..
                }
            ) || (0..self.nodes[id].port_count(Side::Output))
                .any(|p| caches.contains_key(&outgoing[&(id, p)].0))
        });
        if buffered {
            network = self.network(&routers, &outgoing, &incoming, &senders, &sender_limits)?;
        } else if routers.len() > 1 {
            return Err("use finite-capacity Interconnect for multi-hop boards".into());
        } else if let Some(&rid) = routers.first() {
            let Model::Interconnect {
                priority,
                response_latency: latency,
                ..
            } = &self.nodes[rid].model
            else {
                unreachable!()
            };
            network.direct = Some(self.nodes[rid].name.clone());
            response_latency = *latency;
            network.direct_targets.extend(
                (0..self.nodes[rid].port_count(Side::Output))
                    .map(|p| routes[mounted[&outgoing[&(rid, p)].0]].range.start),
            );
            for input in priority {
                port_order.push(output_id(incoming[&(rid, *input)]));
            }
        } else if requestors
            .iter()
            .any(|&id| self.nodes[id].port_count(Side::Output) > 1)
        {
            return Err("multiple request ports must enter a shared router".into());
        }
        for id in senders {
            for port in 0..self.nodes[id].port_count(Side::Output) {
                let sender = output_id((id, port));
                if !port_order.contains(&sender) {
                    port_order.push(sender);
                }
                let dst = outgoing[&(id, port)].0;
                if caches.contains_key(&dst) {
                    network.entries.insert(sender, Receiver::Cache(dst));
                } else if let Some(index) = mounted.get(&dst) {
                    network
                        .entries
                        .insert(sender, Receiver::Target(routes[*index].range.start));
                } else if network.direct.is_some() {
                    network.entries.insert(sender, Receiver::DirectRouter);
                }
            }
        }
        let mut paths = BTreeMap::new();
        for (&id, (_, cfg)) in &caches {
            let range = address_range(cfg.start, cfg.size_bytes)?;
            let mut path = vec![id];
            let mut downstream = outgoing[&(id, 0)].0;
            loop {
                match &self.nodes[downstream].model {
                    Model::Interconnect { ranges, .. } => {
                        let port = ranges.iter().position(|w| w.start <= range.start && w.start.checked_add(w.size_bytes).is_some_and(|end| range.end <= end))
                            .ok_or("cache coverage must lie entirely in one RAM target along its downstream path")?;
                        downstream = outgoing[&(downstream, port as u64)].0;
                    }
                    Model::Cache { config } => {
                        if cfg.line_bytes != config.line_bytes
                            || (!cfg.read_only && config.read_only)
                        {
                            return Err(
                                "incompatible downstream cache line size or write permission"
                                    .into(),
                            );
                        }
                        path.push(downstream);
                        downstream = outgoing[&(downstream, 0)].0;
                    }
                    _ => break,
                }
            }
            let mount = &routes[mounted[&downstream]];
            if mount.target.kind() != memory::MemoryKind::Ram
                || mount.range.start > range.start
                || mount.range.end < range.end
                || !mount.range.start.is_multiple_of(cfg.line_bytes as u64)
            {
                return Err("cache coverage must lie entirely in one RAM target".into());
            }
            if cfg.read_only && !cfg.observe.is_empty() {
                return Err("coherent observation requires a data path".into());
            }
            if cfg.observe.iter().any(|a| !range.contains(a)) {
                return Err("observation outside cache RAM coverage".into());
            }
            paths.insert(id, path);
        }
        for (&id, (_, cfg)) in &caches {
            if cfg.observe.is_empty() {
                continue;
            }
            let ancestors: Vec<_> = ordered
                .iter()
                .copied()
                .filter(|other| {
                    *other != id
                        && caches.get(other).is_some_and(|(_, c)| !c.read_only)
                        && paths[other].contains(&id)
                })
                .collect();
            if ancestors
                .windows(2)
                .any(|pair| !paths[&pair[0]].contains(&pair[1]))
            {
                return Err("coherent observation requires one writable cache path".into());
            }
            network.observation_paths.insert(
                id,
                ancestors
                    .into_iter()
                    .chain(paths[&id].iter().copied())
                    .collect(),
            );
        }
        let target_access = routes
            .iter()
            .map(|mount| {
                (
                    mount.range.start,
                    (mount.range.clone(), mount.target.kind().access_policy()),
                )
            })
            .collect();
        let port_access =
            |port| memory::access::PortAccess::compile(port, &network, &caches, &target_access);
        let mut instruction_access = None;
        let sources: Vec<Requestor> = requestors
            .into_iter()
            .map(|id| {
                let node = &self.nodes[id];
                let label = node.port(Side::Output, 0);
                let source = match &node.model {
                    Model::Traffic {
                        operations,
                        priority,
                    } => Source::Traffic {
                        operations: operations
                            .iter()
                            .enumerate()
                            .map(|(i, op)| {
                                Scheduled::parse(i, op).map_err(Box::new).with_context(|_| {
                                    ContextSnafu {
                                        location: format!("{label} operations[{i}]"),
                                    }
                                })
                            })
                            .collect::<Result<_, _>>()?,
                        priority: *priority,
                    },
                    Model::Core {
                        elf,
                        stack_pointer,
                        cycle,
                        experiment,
                        stack_bytes,
                        difftest,
                        machine_mode,
                        sv39,
                        five_stage,
                        pipeline_config,
                    } => {
                        if instruction_access.replace(port_access(id)).is_some() {
                            return Err(ConfigError::from(format!(
                                "{label}: a board uses one RV64 core"
                            )));
                        }
                        if !*five_stage && !pipeline_config.is_reference() {
                            return Err(ConfigError::from(format!(
                                "{label}: pipeline configuration requires FiveStageCore"
                            )));
                        }
                        if pipeline_config.history_bits > 32 || (pipeline_config.direction_entries == 0 && pipeline_config.history_bits != 0) {
                            return Err(ConfigError::from(format!("{label}: history_bits must be at most 32 and requires a direction table")));
                        }
                        if pipeline_config.history_bits != 0
                            && matches!(
                                pipeline_config.direction_predictor,
                                crate::cpu::DirectionPredictorKind::Static
                                    | crate::cpu::DirectionPredictorKind::Bimodal
                            )
                        {
                            return Err(ConfigError::from(format!(
                                "{label}: history_bits requires gshare or tournament"
                            )));
                        }
                        let cycle = crate::clock::CpuClock::new(crate::clock::Tick(*cycle)).ok_or_else(|| ConfigError::from(format!("{label}: cycle must be positive")))?;
                        if sv39.is_some() && !machine_mode {
                            return Err(ConfigError::from("Sv39 requires machine_mode"));
                        }
                        Source::Core(Box::new(Core {
                            sv39: *sv39,
                            five_stage: *five_stage,
                            pipeline_config: *pipeline_config,
                            image: if let Some(image) = boot_image.take() { image } else { image(elf, *stack_pointer, *stack_bytes, &routes)
                                .map_err(Box::new)
                                .with_context(|_| ContextSnafu {
                                    location: label.clone(),
                                })? },
                            machine_mode: *machine_mode,
                            stack_pointer: *stack_pointer,
                            cycle,
                            experiment: experiment
                                .map(crate::experiment::Config::validate)
                                .transpose()?,
                            difftest: difftest
                                .clone()
                                .map(crate::difftest::Config::validate)
                                .transpose()?,
                        }))
                    }
                    Model::MemoryMover { shared, window, .. } => {
                        let config = crate::devices::dma::Config {
                            shared_start: crate::address::PhysicalAddress(shared.start),
                            shared_bytes: shared.size_bytes,
                            window: *window,
                        };
                        let range = config.shared()?;
                        let route = routes.iter().find(|mount| {
                            mount.range.start <= range.start && range.end <= mount.range.end
                        });
                        if !route.is_some_and(|mount| {
                            mount.target.kind() == memory::MemoryKind::Ram
                                && mount.range.start.is_multiple_of(MAX_TRANSFER_BYTES as u64)
                        }) {
                            return Err(ConfigError::from(format!("{label}: DMA shared window must fit a single RAM route aligned to {MAX_TRANSFER_BYTES} bytes")));
                        }
                        Source::Dma(config)
                    }
                    _ => unreachable!(),
                };
                let data_port = (node.port_count(Side::Output) == 2).then_some(self.nodes.len() + id);
                Ok(Requestor {
                    access: std::sync::Arc::new(port_access(data_port.unwrap_or(id))),
                    id,
                    data_port,
                    name: node.name.clone(),
                    label,
                    source,
                })
            })
            .collect::<Result<_, ConfigError>>()?;
        let data_path: Vec<_> = ordered
            .iter()
            .copied()
            .filter(|id| caches.get(id).is_some_and(|(_, cfg)| !cfg.read_only))
            .collect();
        if data_path.iter().all(|&id| {
            let cfg = &caches[&id].1;
            let range = cfg.start..cfg.start + cfg.size_bytes;
            !sources
                .iter()
                .any(|request| request.access.bypasses_cache(&range, id, &paths))
        }) {
            network.functional_path = Some(data_path);
        }
        for request in &sources {
            let Source::Dma(config) = request.source else {
                continue;
            };
            let shared = config.shared()?;
            let path = request.access.ram_path(&shared).ok_or_else(|| {
                format!(
                    "{}: DMA shared RAM is unreachable from the request port",
                    request.label
                )
            })?;
            if let memory::access::RamPath::Cached { line_bytes, .. } = path
                && line_bytes < MAX_TRANSFER_BYTES
            {
                return Err(format!(
                    "{}: cache line smaller than DMA transfer width",
                    request.label
                )
                .into());
            }
            for peer in &sources {
                let data = u64::from(peer.data_port.is_some());
                let label = |port| self.nodes[peer.id].port(Side::Output, port);
                if peer.data_port.is_some() && peer.access.ram_path(&shared).is_none() {
                    return Err(format!(
                        "{}: DMA shared RAM is unreachable from the CPU data port",
                        label(data)
                    )
                    .into());
                }
                let fetch = peer.data_port.and(instruction_access.as_ref());
                for (port, access) in [(data, Some(peer.access.as_ref())), (0, fetch)] {
                    if access.is_some_and(|access| access.conflicts_with(&shared, path)) {
                        return Err(format!(
                            "{}: DMA shared window overlaps cache coverage outside the common data path with {}",
                            request.label, label(port)
                        ).into());
                    }
                }
            }
        }
        let mut target_names = std::collections::BTreeSet::new();
        for mount in &routes {
            if !target_names.insert(&mount.label) {
                return Err(format!("duplicate target port name {}", mount.label).into());
            }
        }
        Ok(Plan {
            caches,
            cache_offer_limits,
            network,
            response_latency,
            sources,
            routes,
            port_order,
            interrupts,
        })
    }

    fn network(
        &self,
        routers: &[usize],
        outgoing: &BTreeMap<Port, Port>,
        incoming: &BTreeMap<Port, Port>,
        sources: &[usize],
        sender_limits: &[usize],
    ) -> Result<memory::fabric::Network, ConfigError> {
        use memory::fabric::{Hop, Ingress, Link, Network};
        let indices: BTreeMap<_, _> = routers
            .iter()
            .enumerate()
            .map(|(i, &node)| (node, i))
            .collect();
        let ingress = |(node, port): Port| -> Result<Ingress, ConfigError> {
            let Model::Interconnect { priority, .. } = &self.nodes[node].model else {
                return Err("network request outputs must enter an interconnect".into());
            };
            Ok(Ingress {
                hop: indices[&node],
                rank: priority
                    .iter()
                    .position(|&p| p == port)
                    .expect("validated priority"),
            })
        };
        let mut net = Network::default();
        for &node in sources {
            for port in 0..self.nodes[node].port_count(Side::Output) {
                if !indices.contains_key(&outgoing[&(node, port)].0) {
                    continue;
                }
                net.entries.insert(
                    if port == 0 {
                        node
                    } else {
                        self.nodes.len() + node
                    },
                    Receiver::Router(ingress(outgoing[&(node, port)])?),
                );
            }
        }
        let mut depths = vec![0; routers.len()];
        let mut names = std::collections::BTreeSet::new();
        for &node in routers {
            if !names.insert(&self.nodes[node].name) {
                return Err(
                    format!("duplicate interconnect name {}", self.nodes[node].name).into(),
                );
            }
            let Model::Interconnect {
                ranges,
                priority,
                capacity,
                forward_latency,
                bandwidth,
                response_latency,
                ..
            } = &self.nodes[node].model
            else {
                unreachable!()
            };
            let offer_limits: Vec<_> = priority
                .iter()
                .map(|p| sender_limits[incoming[&(node, *p)].0])
                .collect();
            let capacity = match capacity {
                Some(0) => return Err("interconnect needs positive capacity".into()),
                Some(n) => *n,
                None if routers.len() == 1 => sender_limits[node].max(1),
                None => {
                    return Err(
                        "each interconnect in a buffered network needs positive capacity".into(),
                    );
                }
            };
            let mut links = Vec::new();
            for (port, window) in ranges.iter().enumerate() {
                let dest = outgoing[&(node, port as u64)];
                let range = address_range(window.start, window.size_bytes)?;
                let receiver = if let Model::Interconnect {
                    ranges: downstream, ..
                } = &self.nodes[dest.0].model
                {
                    let next = ingress(dest)?;
                    depths[next.hop] = depths[next.hop].max(depths[indices[&node]] + 1);
                    let mut coverage = downstream
                        .iter()
                        .map(|w| address_range(w.start, w.size_bytes))
                        .collect::<Result<Vec<_>, _>>()?;
                    coverage.sort_by_key(|r| r.start);
                    let mut end = range.start;
                    for child in coverage {
                        if child.start <= end {
                            end = end.max(child.end);
                        }
                    }
                    if end < range.end {
                        return Err(format!(
                            "{}: window lacks downstream coverage",
                            self.nodes[node].port(Side::Output, port as u64)
                        )
                        .into());
                    }
                    Receiver::Router(next)
                } else if matches!(self.nodes[dest.0].model, Model::Cache { .. }) {
                    Receiver::Cache(dest.0)
                } else {
                    Receiver::Target(range.start)
                };
                links.push(Link { range, receiver });
            }
            net.hops.push(Hop {
                name: self.nodes[node].name.clone(),
                depth: depths[indices[&node]],
                capacity,
                offer_limits,
                bandwidth: *bandwidth,
                forward: *forward_latency,
                response: *response_latency,
                links,
            });
        }
        Ok(net)
    }

    fn check_interrupts(&self) -> Result<Interrupts, ConfigError> {
        let timers = self
            .nodes
            .iter()
            .filter(|n| matches!(n.model, Model::MachineTimer { .. }))
            .count();
        if timers > 1 {
            return Err("a single-hart board supports at most one machine timer".into());
        }
        let mut timer_connected = false;
        let mut interrupts = Interrupts::default();
        for edge in &self.interrupt_connections {
            for endpoint in [&edge.source, &edge.target] {
                if endpoint.graph_id != self.graph_id || endpoint.node >= self.nodes.len() as u64 {
                    return Err(
                        "invalid interrupt endpoint or cross-board interrupt connection".into(),
                    );
                }
            }
            let id = edge.source.node as usize;
            if matches!(
                self.nodes[edge.target.node as usize].model,
                Model::PlatformDevice {
                    device: crate::devices::Kind::Plic
                }
            ) {
                let port = u32::try_from(edge.target.port).map_err(|_| "invalid PLIC source")?;
                if edge.source.port != 0
                    || !matches!(
                        self.nodes[id].model,
                        Model::MemoryMover { .. } | Model::VirtioBlock
                    )
                    || interrupts.plic.values().any(|&v| v == port)
                    || interrupts.plic.insert(id, port).is_some()
                {
                    return Err("invalid or duplicate PLIC connection".into());
                }
                continue;
            }
            if edge.source.port != 0
                || !matches!(
                    self.nodes[edge.target.node as usize].model,
                    Model::Core {
                        machine_mode: true,
                        ..
                    }
                )
            {
                return Err(
                    "interrupt connection requires a device output and a machine-mode core".into(),
                );
            }
            match (&self.nodes[id].model, edge.target.port) {
                (Model::MachineTimer { .. }, 0) if !timer_connected => timer_connected = true,
                (Model::MemoryMover { .. }, 1) if interrupts.machine_external.is_none() => {
                    interrupts.machine_external = Some(id)
                }
                _ => {
                    return Err(
                        "invalid or duplicate machine timer or external interrupt connection"
                            .into(),
                    );
                }
            }
        }
        if timers != usize::from(timer_connected) {
            return Err("each machine timer needs exactly one interrupt connection".into());
        }
        Ok(interrupts)
    }

    fn label(&self, (id, index): Port, side: Side) -> String {
        self.nodes[id].port(side, index)
    }
}

fn resolve_qos_policy(
    policy: &BoardQosPolicy,
    nodes: &[Node],
) -> Result<memory::dram::QosPolicyConfig, String> {
    let resolve = |name: &str| {
        nodes
            .iter()
            .position(|node| node.name == name)
            .map(|id| memory::dram::RequestorId(id as u64))
            .ok_or_else(|| format!("QoS policy references unknown requestor {name}"))
    };
    match policy {
        BoardQosPolicy::RequestPriority => Ok(memory::dram::QosPolicyConfig::RequestPriority),
        BoardQosPolicy::FixedPriority {
            default_priority,
            requestor_priorities,
        } => Ok(memory::dram::QosPolicyConfig::FixedPriority {
            default_priority: memory::dram::QosPriority(*default_priority),
            requestor_priorities: requestor_priorities
                .iter()
                .map(|(name, priority)| Ok((resolve(name)?, memory::dram::QosPriority(*priority))))
                .collect::<Result<_, String>>()?,
        }),
        BoardQosPolicy::ProportionalFair {
            weight,
            requestor_scores,
        } => Ok(memory::dram::QosPolicyConfig::ProportionalFair {
            weight: *weight,
            requestor_scores: requestor_scores
                .iter()
                .map(|(name, score)| Ok((resolve(name)?, *score)))
                .collect::<Result<_, String>>()?,
        }),
    }
}
impl Node {
    fn is_requestor(&self) -> bool {
        matches!(
            self.model,
            Model::Traffic { .. } | Model::Core { .. } | Model::MemoryMover { .. }
        )
    }

    fn forwards_requests(&self) -> bool {
        matches!(self.model, Model::Cache { .. } | Model::Interconnect { .. })
    }

    fn port_count(&self, side: Side) -> u64 {
        match (&self.model, side) {
            (Model::Cache { .. } | Model::MemoryMover { .. }, _) => 1,
            (Model::Interconnect { inputs, .. }, Side::Input) => *inputs,
            (Model::Interconnect { ranges, .. }, Side::Output) => ranges.len() as u64,
            (Model::Core { .. }, Side::Output) => 2,
            (_, Side::Input) => u64::from(!self.is_requestor()),
            (_, Side::Output) => u64::from(self.is_requestor()),
        }
    }

    fn port(&self, side: Side, index: u64) -> String {
        let name = &self.name;
        match (&self.model, side, index) {
            (Model::Interconnect { .. }, Side::Input, i) => format!("{name}.inputs[{i}]"),
            (Model::Interconnect { .. }, Side::Output, i) => format!("{name}.outputs[{i}]"),
            (Model::Core { .. }, Side::Output, 0) => format!("{name}.ifetch"),
            (Model::Core { .. }, Side::Output, 1) => format!("{name}.daccess"),
            (_, Side::Input, 0) if !self.is_requestor() => format!("{name}.input"),
            (Model::MemoryMover { .. }, Side::Input, 0) => format!("{name}.input"),
            (Model::Cache { .. }, Side::Output, 0) => format!("{name}.requests"),
            (_, Side::Output, 0) if self.is_requestor() => format!("{name}.requests"),
            (_, Side::Input, i) => format!("{name}.input[{i}]"),
            (_, Side::Output, i) => format!("{name}.output[{i}]"),
        }
    }

    fn check_router(&self, inputs: u64, ranges: &[Window], priority: &[u64]) -> Result<(), String> {
        if inputs == 0 || priority.len() as u64 != inputs {
            return Err(format!(
                "{}.inputs: priority must list all ingress ports once and inputs must be positive",
                self.name
            ));
        }
        let mut seen = vec![false; priority.len()];
        for &index in priority {
            let port = self.port(Side::Input, index);
            if index >= inputs {
                return Err(format!("{port}: priority names an unknown ingress"));
            }
            if std::mem::replace(&mut seen[index as usize], true) {
                return Err(format!("{port}: duplicate ingress in priority"));
            }
        }
        if ranges.is_empty() {
            return Err(format!(
                "{}.outputs: router needs at least one address range",
                self.name
            ));
        }
        let mut windows = ranges
            .iter()
            .enumerate()
            .map(|(i, range)| {
                address_range(range.start, range.size_bytes)
                    .map(|range| (range, i))
                    .map_err(|err| format!("{}: {err}", self.port(Side::Output, i as u64)))
            })
            .collect::<Result<Vec<_>, _>>()?;
        windows.sort_unstable_by_key(|(range, _)| range.start);
        for pair in windows.windows(2) {
            let [(a, i), (b, j)] = pair else {
                unreachable!()
            };
            if a.end > b.start {
                return Err(format!(
                    "{} overlaps {}",
                    self.port(Side::Output, *i as u64),
                    self.port(Side::Output, *j as u64)
                ));
            }
        }
        Ok(())
    }

    fn mount(
        &self,
        node_id: usize,
        window: Option<(&Window, &str)>,
        nodes: &[Node],
    ) -> Result<Mount, String> {
        use memory::{MemoryConfig, Route, Target};

        let label = self.port(Side::Input, 0);
        let err = |message| format!("{label}: {message}");
        let positive = |size: u64, what| {
            usize::try_from(size)
                .ok()
                .filter(|&size| size != 0)
                .ok_or_else(|| err(format!("{what} must be positive and fit the platform")))
        };
        let ram_size = |bytes| {
            let size = positive(bytes, "size_bytes")?;
            (size <= isize::MAX as usize)
                .then_some(size)
                .ok_or_else(|| err("size_bytes exceeds the platform allocation limit".into()))
        };
        let router_base = window.map_or(0, |(window, _)| window.start);
        if let Model::MemoryMover { addr, latency, .. } = self.model {
            let size = crate::devices::dma::Register::SPAN as u64;
            if !addr.is_multiple_of(8) {
                return Err(err("DMA MMIO address must be aligned to 8 bytes".into()));
            }
            if let Some((window, _)) = window
                && (window.start, window.size_bytes) != (addr, size)
            {
                return Err(err("DMA MMIO window must match the register range".into()));
            }
            return Ok(Mount {
                target: MountTarget::Dma {
                    source: node_id,
                    latency,
                },
                range: address_range(addr, size).map_err(err)?,
                label,
            });
        }
        if let Model::MachineTimer {
            addr,
            clock,
            latency,
        } = self.model
        {
            if addr % 8 != 0 {
                return Err(err("timer address must be 8-byte aligned".into()));
            }
            let latency = std::num::NonZeroU64::new(latency)
                .ok_or_else(|| err("timer latency must be positive".into()))?;
            if let Some((window, _)) = window
                && (window.start, window.size_bytes) != (addr, 16)
            {
                return Err(err(
                    "timer window must match the 16-byte register range".into()
                ));
            }
            return Ok(Mount {
                target: MountTarget::Timer {
                    base: addr,
                    clock,
                    latency,
                },
                range: address_range(addr, 16).map_err(err)?,
                label,
            });
        }
        if let Model::SimpleUart {
            addr,
            size_bytes,
            latency,
        } = self.model
        {
            let latency = std::num::NonZeroU64::new(latency)
                .ok_or_else(|| err("latency must be positive".into()))?;
            let size = positive(size_bytes, "size_bytes")?;
            if let Some((window, _)) = window
                && (window.start, window.size_bytes) != (addr, size_bytes)
            {
                return Err(err("console window must match target range".into()));
            }
            return Ok(Mount {
                target: MountTarget::Console {
                    base: addr,
                    size,
                    latency,
                },
                range: address_range(addr, size_bytes).map_err(err)?,
                label,
            });
        }
        if matches!(
            self.model,
            Model::PlatformDevice { .. } | Model::VirtioBlock
        ) {
            let (address, _) = window.ok_or("platform device requires an address window")?;
            return Ok(Mount {
                target: match self.model {
                    Model::PlatformDevice { device } => MountTarget::PlatformDevice { device },
                    _ => MountTarget::VirtioBlock { source: node_id },
                },
                range: address_range(address.start, address.size_bytes)?,
                label,
            });
        }
        let native_dram_qos_policy = match &self.model {
            Model::NativeDram { qos_policy, .. } => Some(qos_policy),
            _ => None,
        };
        let (base, size, target) = match self.model {
            Model::FixedRam {
                bandwidth,
                issue_interval,
                size_bytes,
                latency,
                capacity,
            } => (
                router_base,
                size_bytes,
                MountTarget::Memory(MemoryConfig::Route(Route {
                    base: router_base,
                    target: Target::FixedRam {
                        bandwidth,
                        issue_interval: crate::clock::Tick(issue_interval),
                        size_bytes: ram_size(size_bytes)?,
                        latency,
                        capacity: positive(capacity, "capacity")?,
                    },
                })),
            ),
            #[cfg(feature = "ramulator")]
            Model::Ramulator {
                size_bytes,
                ticks_per_second,
                preset,
            } => {
                let size = ram_size(size_bytes)?;
                preset.instantiate(ticks_per_second, size).map_err(err)?;
                (
                    router_base,
                    size_bytes,
                    MountTarget::Memory(MemoryConfig::Route(Route {
                        base: router_base,
                        target: Target::Ramulator {
                            size_bytes: size,
                            ticks_per_second,
                            preset,
                        },
                    })),
                )
            }
            Model::DualBankRam {
                size_bytes,
                latency,
                bank_bytes,
            } => {
                if bank_bytes >= size_bytes {
                    return Err(err("bank_bytes must be smaller than size_bytes".into()));
                }
                (
                    router_base,
                    size_bytes,
                    MountTarget::Memory(MemoryConfig::Route(Route {
                        base: router_base,
                        target: Target::BankedRam {
                            size_bytes: ram_size(size_bytes)?,
                            latency,
                            bank_bytes: positive(bank_bytes, "bank_bytes")?,
                        },
                    })),
                )
            }
            Model::Exit { addr, width_bytes } => {
                if !matches!(width_bytes, 1 | 2 | 4 | 8) || addr % width_bytes != 0 {
                    return Err(err("exit width must be 1, 2, 4 or 8 bytes and addr must be aligned to that width".into()));
                }
                (
                    addr,
                    width_bytes,
                    MountTarget::Memory(MemoryConfig::Route(Route {
                        base: addr,
                        target: Target::ExitMmio {
                            width: width_bytes as usize,
                            latency: 1,
                        },
                    })),
                )
            }
            Model::NativeDram {
                size_bytes,
                ticks_per_second,
                controller,
                preset,
                ranks_per_channel,
                channels,
                page_policy,
                max_accesses_per_row,
                address_mapping,
                enable_dram_powerdown,
                qos_priorities,
                ..
            } => {
                let size = ram_size(size_bytes)?;
                let settings = match controller {
                    Some(settings) => settings,
                    None => memory::dram::ControllerSettings::gem5_defaults(ticks_per_second)
                        .map_err(err)?,
                };
                settings.validate().map_err(err)?;
                let end = router_base
                    .checked_add(size as u64)
                    .ok_or_else(|| err("native DRAM aperture overflows u64".into()))?;
                let config = memory::dram::Config::from_preset(
                    preset,
                    crate::address::PhysicalAddress(router_base)
                        ..crate::address::PhysicalAddress(end),
                    ticks_per_second,
                )
                .map_err(|error| err(error.to_string()))?
                .with_ranks(ranks_per_channel)
                .map_err(|error| err(error.to_string()))?
                .with_channels(channels)
                .map_err(|error| err(error.to_string()))?;
                let defaults = config.snapshot();
                let config = config
                    .with_page_policy(
                        page_policy.unwrap_or(defaults.page_policy),
                        max_accesses_per_row.unwrap_or(defaults.max_accesses_per_row),
                    )
                    .with_address_mapping(address_mapping)
                    .with_powerdown(enable_dram_powerdown)
                    .with_qos_priorities(qos_priorities)
                    .map_err(|error| err(error.to_string()))?
                    .with_qos_policy(
                        resolve_qos_policy(
                            native_dram_qos_policy.expect("native DRAM policy"),
                            nodes,
                        )
                        .map_err(&err)?,
                    )
                    .map_err(|error| err(error.to_string()))?;
                (
                    router_base,
                    size_bytes,
                    MountTarget::Memory(MemoryConfig::NativeDram { config, settings }),
                )
            }
            _ => unreachable!(),
        };
        if let MountTarget::Memory(MemoryConfig::Route(Route {
            target: Target::FixedRam { latency: 0, .. } | Target::BankedRam { latency: 0, .. },
            ..
        })) = &target
        {
            return Err(err("latency must be positive".into()));
        }
        if let Some((window, output)) = window
            && (window.start, window.size_bytes) != (base, size)
        {
            return Err(format!(
                "{output} range must match {label} ({base:#x}, {size} bytes)"
            ));
        }
        let range = address_range(base, size).map_err(err)?;
        Ok(Mount {
            target,
            range,
            label,
        })
    }
}

impl Scheduled {
    fn parse(id: usize, raw: &Value) -> Result<Self, ConfigError> {
        let op: Operation = serde_json::from_value(raw.clone()).context(DecodeSnafu {
            location: "operation",
        })?;
        let (at, address, operation) = match op {
            Operation::Read {
                at,
                addr,
                size_bytes,
            } => (
                at,
                addr,
                memory::Operation::Read {
                    size: usize::try_from(size_bytes)
                        .map_err(|_| "size_bytes exceeds platform size")?,
                },
            ),
            Operation::Write { at, addr, data } => (at, addr, memory::Operation::Write { data }),
        };
        Ok(Self {
            at,
            id: id as u64,
            address,
            operation,
        })
    }
}

fn address_range(base: u64, size: u64) -> Result<Range<u64>, String> {
    if size == 0 {
        return Err("address range must be nonempty".into());
    }
    let end = base
        .checked_add(size)
        .ok_or("address range end overflows u64")?;
    Ok(base..end)
}

fn image(
    bytes: &[u8],
    sp: u64,
    stack_bytes: u64,
    routes: &[Mount],
) -> Result<elf::Image, ConfigError> {
    const STACK_ALIGNMENT: u64 = 16;
    let bottom = sp
        .checked_sub(stack_bytes)
        .filter(|_| {
            stack_bytes > 0
                && stack_bytes.is_multiple_of(STACK_ALIGNMENT)
                && sp.is_multiple_of(STACK_ALIGNMENT)
        })
        .ok_or("stack_pointer needs one aligned 16-byte stack slot")?;
    let ram = routes
        .iter()
        .find(|mount| {
            mount.target.kind() == memory::MemoryKind::Ram
                && mount.range.start <= bottom
                && sp <= mount.range.end
        })
        .ok_or("stack_pointer must have stack space in connected RAM")?;
    elf::load_at(bytes, ram.range.clone(), sp, stack_bytes).with_context(|_| ImageSnafu {
        location: ram.label.clone(),
    })
}

mod p6;

use super::*;
use std::io;

#[derive(Clone, Copy)]
struct Window {
    start: u64,
    last: u64,
    latency: u128,
    hit: bool,
    read_only: bool,
    crosses_line: bool,
}

struct Functional<'s, 'a> {
    system: &'s mut System<'a>,
}

impl System<'_> {
    pub fn functional_access(&mut self, request: &Request) -> Result<ResponseResult, String> {
        self.synchronous_access(request, false)
            .map(|(response, _)| response)
    }

    pub fn atomic_access(&mut self, request: &Request) -> Result<(ResponseResult, Tick), String> {
        self.synchronous_access(request, true)
    }

    fn synchronous_access(
        &mut self,
        request: &Request,
        atomic: bool,
    ) -> Result<(ResponseResult, Tick), String> {
        let fault = |reason| Ok((ResponseResult::Fault(reason), Tick(0)));
        let span = match access::AccessSpan::new(request.address, request.operation.size()) {
            Ok(span) => span,
            Err(reason) => return fault(reason),
        };
        let ranges = self.windows(request.source, atomic.then_some(span))?;
        let Some((base, range)) = ranges
            .into_iter()
            .find(|(_, range)| range.start <= span.start.0 && span.start.0 <= range.last)
        else {
            return fault(Fault::Unmapped);
        };
        if span.last.0 > range.last {
            return fault(Fault::CrossesRoute);
        }
        if range.read_only && request.operation.carries_write_data() {
            return fault(Fault::InvalidMmioAccess);
        }
        if range.crosses_line {
            return fault(Fault::RequestTooLarge);
        }
        let latency = if atomic {
            let target = self.routes[&base]
                .target
                .atomic_latency()
                .ok_or("target does not support atomic mode")?;
            if let Err(reason) = self.check_target_access(base, request) {
                return fault(reason);
            }
            let total = range.latency + if range.hit { 0 } else { u128::from(target.0) };
            Tick(u64::try_from(total).map_err(|_| "atomic latency overflow")?)
        } else {
            Tick(0)
        };
        if self.routes[&base].kind != MemoryKind::Ram {
            return fault(Fault::InvalidMmioAccess);
        }
        let mut memory = self.guest_memory()?;
        let response = match &request.operation {
            Operation::Write { data } => {
                memory
                    .write(request.address, data)
                    .map_err(|e| e.to_string())?;
                ResponseResult::WriteAck
            }
            Operation::Read { .. } | Operation::Fetch { .. } | Operation::PageTableRead => {
                let mut data = vec![0; request.operation.size()];
                memory
                    .read(request.address, &mut data)
                    .map_err(|e| e.to_string())?;
                ResponseResult::ReadData(data.into())
            }
            Operation::Atomic { .. } | Operation::CompareExchange { .. } => {
                return Err("synchronous access does not execute ISA atomic operations".into());
            }
        };
        Ok((response, latency))
    }

    pub fn address_ranges(
        &self,
        port: SourceId,
    ) -> Result<Vec<std::ops::RangeInclusive<PhysicalAddress>>, String> {
        let mut ranges = self.windows(port, None)?;
        ranges.sort_unstable_by_key(|(_, range)| range.start);
        Ok(ranges
            .into_iter()
            .map(|(_, range)| PhysicalAddress(range.start)..=PhysicalAddress(range.last))
            .collect())
    }

    fn windows(
        &self,
        port: SourceId,
        access: Option<access::AccessSpan>,
    ) -> Result<Vec<(u64, Window)>, String> {
        if !self.ports.ids().any(|id| id == port) {
            return Err(format!("unknown request port {port}"));
        }
        let mut ranges = Vec::new();
        let mut pending = vec![(
            self.network.entries.get(&port).copied(),
            Window {
                start: 0,
                last: u64::MAX,
                latency: 0,
                hit: false,
                read_only: false,
                crosses_line: false,
            },
        )];
        while let Some((receiver, mut window)) = pending.pop() {
            match receiver {
                Some(Receiver::Router(input)) => {
                    let hop = &self.network.hops[input.hop];
                    if !window.hit {
                        window.latency += u128::from(hop.forward) + u128::from(hop.response);
                    }
                    for link in &hop.links {
                        if access.is_some_and(|span| !link.range.contains(&span.start.0)) {
                            continue;
                        }
                        let start = window.start.max(link.range.start);
                        if start < link.range.end && start <= window.last {
                            pending.push((
                                Some(link.receiver),
                                Window {
                                    start,
                                    last: window.last.min(link.range.end - 1),
                                    ..window
                                },
                            ));
                        }
                    }
                }
                Some(Receiver::Cache(id)) => {
                    let next = *self
                        .network
                        .entries
                        .get(&id)
                        .ok_or("cache output is unbound")?;
                    let cache = &self.caches[&id];
                    let cfg = &cache.config;
                    window.read_only |= cfg.read_only;
                    if let Some(span) = access
                        && !window.hit
                    {
                        let addr = span.start.0;
                        window.latency += u128::from(cfg.lookup_latency);
                        let coverage = cfg.coverage();
                        if addr < coverage.start {
                            window.last = window.last.min(coverage.start - 1);
                        }
                        if coverage.contains(&addr) {
                            window.last = window.last.min(coverage.end - 1);
                            let line = cfg.line_bytes as u64;
                            window.crosses_line |= addr / line != span.last.0 / line;
                            window.hit = cache.model.observe(addr).is_some();
                            window.latency += u128::from(cfg.data_latency);
                            if !window.hit {
                                window.latency += u128::from(cfg.install_latency)
                                    + u128::from(cfg.response_latency);
                            }
                        } else {
                            window.latency +=
                                u128::from(cfg.bypass_latency) + u128::from(cfg.response_latency);
                        }
                    }
                    pending.push((Some(next), window));
                }
                terminal => {
                    for (&base, route) in self.routes.range(..=window.last) {
                        let connected = match terminal {
                            None => true,
                            Some(Receiver::Target(target)) => target == base,
                            Some(Receiver::DirectRouter) => {
                                self.network.direct_targets.contains(&base)
                            }
                            _ => unreachable!(),
                        };
                        if connected && route.end >= window.start {
                            let mut result = Window {
                                start: base.max(window.start),
                                last: route.end.min(window.last),
                                ..window
                            };
                            if !result.hit
                                && matches!(terminal, None | Some(Receiver::DirectRouter))
                            {
                                result.latency += u128::from(self.response_latency);
                            }
                            ranges.push((base, result));
                        }
                    }
                }
            }
        }
        Ok(ranges)
    }

    pub fn guest_memory(&mut self) -> Result<impl GuestMemory + '_, String> {
        if self.live.values().any(|requests| !requests.is_empty()) {
            return Err("functional memory requires completed memory requests".into());
        }
        self.device_memory()
    }

    pub(super) fn ram_busy(&self) -> bool {
        self.live
            .values()
            .flat_map(|requests| requests.values())
            .any(|tx| {
                let req = &self.transactions[tx].record.request;
                self.route(req.address.0, req.operation.size())
                    .is_ok_and(|base| self.routes[&base].kind == MemoryKind::Ram)
            })
    }

    pub(super) fn device_memory(&mut self) -> Result<impl GuestMemory + '_, String> {
        if self.instruction_sync.is_some()
            || self
                .sources
                .values()
                .filter_map(RegisteredSource::as_cpu)
                .any(|cpu| cpu.buffered_writes().0 != 0)
        {
            return Err("functional memory requires completed memory requests and stores".into());
        }
        if !self.caches.is_empty() && self.network.functional_path.is_none() {
            return Err("functional memory requires a single writable cache path".into());
        }
        Ok(Functional { system: self })
    }
}

impl Functional<'_, '_> {
    fn ram_base(&self, address: PhysicalAddress, len: usize) -> io::Result<u64> {
        self.system
            .route(address.0, len)
            .ok()
            .filter(|base| self.system.routes[base].kind == MemoryKind::Ram)
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }
}

impl GuestMemory for Functional<'_, '_> {
    fn contains(&self, address: PhysicalAddress, length: u64) -> bool {
        usize::try_from(length).is_ok_and(|len| self.ram_base(address, len).is_ok())
    }

    fn read(&self, address: PhysicalAddress, bytes: &mut [u8]) -> io::Result<()> {
        let base = self.ram_base(address, bytes.len())?;
        let data = self.system.routes[&base]
            .target
            .ram_slice((address.0 - base) as usize, bytes.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        bytes.copy_from_slice(data);
        for id in self.system.network.functional_path.iter().flatten().rev() {
            self.system.caches[id].model.overlay(address.0, bytes);
        }
        Ok(())
    }

    fn write(&mut self, address: PhysicalAddress, bytes: &[u8]) -> io::Result<()> {
        let base = self.ram_base(address, bytes.len())?;
        self.system
            .routes
            .get_mut(&base)
            .unwrap()
            .target
            .initialize((address.0 - base) as usize, bytes)
            .map_err(io::Error::other)?;
        for cache in self.system.caches.values_mut() {
            cache.model.patch_resident(address.0, bytes);
        }
        self.system.storage.invalidate(None, address.0, bytes.len());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cache::Action;

    #[test]
    fn atomic_mode_rejects_multi_line_and_read_only_writes_before_mutation() {
        let mut system = hierarchy();
        let mut request = Request {
            source: 3,
            initiator: Some(3),
            id: 0,
            address: PhysicalAddress(0),
            operation: Operation::Write { data: vec![0; 16] },
            priority: 0,
        };
        assert_eq!(
            system.atomic_access(&request).unwrap(),
            (ResponseResult::Fault(Fault::RequestTooLarge), Tick(0))
        );
        request.source = 4;
        request.initiator = Some(4);
        request.operation = Operation::Write { data: vec![0; 4] };
        assert_eq!(
            system.atomic_access(&request).unwrap(),
            (ResponseResult::Fault(Fault::InvalidMmioAccess), Tick(0))
        );
        assert_eq!(
            system.functional_access(&request).unwrap(),
            ResponseResult::Fault(Fault::InvalidMmioAccess)
        );
        let mut bytes = [0; 16];
        system
            .guest_memory()
            .unwrap()
            .read(PhysicalAddress(0), &mut bytes)
            .unwrap();
        assert_eq!(bytes, [3; 16]);
    }

    #[test]
    fn atomic_latency_follows_the_request_to_the_first_hit_or_ram() {
        let mut system = routed();
        let mut request = Request {
            source: 5,
            initiator: Some(5),
            id: 1,
            address: PhysicalAddress(4),
            operation: Operation::Read { size: 4 },
            priority: 0,
        };
        assert_eq!(
            system.atomic_access(&request).unwrap(),
            (ResponseResult::ReadData([3; 4].into()), Tick(8))
        );
        request.address = PhysicalAddress(24);
        assert_eq!(
            system.atomic_access(&request).unwrap(),
            (ResponseResult::ReadData([0; 4].into()), Tick(11))
        );
        request.address = PhysicalAddress(0);
        assert_eq!(
            system.functional_access(&request).unwrap(),
            ResponseResult::Fault(Fault::Unmapped)
        );
    }

    fn routed() -> System<'static> {
        let mut system = hierarchy();
        let mut network = system.network.clone();
        network.direct_targets.insert(0);
        network.entries.insert(1, Receiver::DirectRouter);
        network
            .entries
            .insert(5, Receiver::Router(fabric::Ingress { hop: 0, rank: 0 }));
        network.hops.push(fabric::Hop {
            name: "bus".into(),
            depth: 0,
            capacity: 1,
            bandwidth: None,
            forward: 3,
            response: 4,
            offer_limits: vec![1],
            links: vec![fabric::Link {
                range: 4..80,
                receiver: Receiver::Cache(3),
            }],
        });
        system
            .mount(Route {
                base: 64,
                target: Target::ExitMmio {
                    width: 8,
                    latency: 1,
                },
            })
            .unwrap();
        system.with_network(network)
    }

    #[test]
    fn ranges_propagate_through_cache_and_intersect_router_windows() {
        let system = routed();
        assert_eq!(
            system.address_ranges(5).unwrap(),
            [PhysicalAddress(4)..=PhysicalAddress(63)]
        );
        assert_eq!(
            system.address_ranges(2).unwrap(),
            [PhysicalAddress(0)..=PhysicalAddress(63)]
        );
    }

    fn hierarchy() -> System<'static> {
        let mut network = fabric::Network {
            functional_path: Some(vec![3, 1]),
            ..Default::default()
        };
        network.entries.insert(3, fabric::Receiver::Cache(1));
        network.entries.insert(2, fabric::Receiver::Cache(1));
        network.entries.insert(4, fabric::Receiver::Cache(2));
        network.entries.insert(1, fabric::Receiver::Target(0));
        let mut system = System::new(vec![1, 2, 3, 4, 5])
            .unwrap()
            .with_network(network);
        system
            .mount(Route {
                base: 0,
                target: Target::FixedRam {
                    size_bytes: 64,
                    latency: 2,
                    capacity: 1,
                    issue_interval: Tick(0),
                    bandwidth: None,
                },
            })
            .unwrap();
        for (id, name) in [(1, "l2"), (2, "icache"), (3, "dcache")] {
            let config=serde_json::from_value(serde_json::json!({
                "read_only":id==2,"start":0,"size_bytes":64,"line_bytes":8,"sets":2,
                "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]
            })).unwrap();
            system.add_cache(id, name.into(), config, 1).unwrap();
            let model = &mut system.caches.get_mut(&id).unwrap().model;
            for address in [0, 8] {
                let op = if id == 2 {
                    Operation::Fetch { size: 1 }
                } else {
                    Operation::Write {
                        data: vec![id as u8; 8],
                    }
                };
                model.lookup(address, op, true).unwrap();
                model
                    .complete(ResponseResult::ReadData([0; 8].into()))
                    .unwrap();
            }
        }
        system
    }

    #[test]
    fn device_sees_dirty_data_and_updates_resident_lines_without_timing_effects() {
        let mut system = hierarchy();
        let stats: Vec<_> = system
            .caches
            .values()
            .map(|c| c.model.stats.clone())
            .collect();
        {
            let mut memory = system.guest_memory().unwrap();
            let mut data = [0; 4];
            memory.read(PhysicalAddress(6), &mut data).unwrap();
            assert_eq!(data, [3; 4]);
            memory.write(PhysicalAddress(7), &[42, 43]).unwrap();
            memory.read(PhysicalAddress(6), &mut data).unwrap();
            assert_eq!(data, [3, 42, 43, 3]);
        }
        for (cache, before) in system.caches.values().zip(stats) {
            assert_eq!(cache.model.observe(7), Some(42));
            assert_eq!(cache.model.observe(8), Some(43));
            assert_eq!(cache.model.stats, before);
        }
        assert_eq!(
            system.routes[&0].target.ram_slice(6, 4),
            Some([0, 42, 43, 0].as_slice())
        );
        assert_eq!(system.queue.now(), Tick(0));
    }

    #[test]
    fn device_write_invalidates_only_overlapping_cpu_reservations() {
        for (address, expected) in [(4, 1u64), (8, 0)] {
            let mut system = hierarchy();
            let atomic = |kind| Operation::Atomic {
                kind,
                width: AtomicWidth::Double,
                operand: 99,
            };
            system
                .caches
                .get_mut(&3)
                .unwrap()
                .model
                .lookup(0, atomic(AtomicKind::LoadReserved), true)
                .unwrap();
            system
                .guest_memory()
                .unwrap()
                .write(PhysicalAddress(address), &[42])
                .unwrap();
            let sc = system
                .caches
                .get_mut(&3)
                .unwrap()
                .model
                .lookup(0, atomic(AtomicKind::StoreConditional), true)
                .unwrap();
            assert_eq!(
                sc,
                Action::HitRespond(ResponseResult::ReadData(expected.to_le_bytes().into()))
            );
        }
    }

    #[test]
    fn pending_request_blocks_functional_access_before_acceptance() {
        let mut system = hierarchy();
        system
            .reserve(
                Request {
                    source: 3,
                    initiator: Some(3),
                    id: 0,
                    address: PhysicalAddress(0),
                    operation: Operation::Read { size: 8 },
                    priority: 0,
                },
                1,
            )
            .unwrap();
        assert!(system.guest_memory().is_err());
        assert!(system.ram_busy());
    }
}

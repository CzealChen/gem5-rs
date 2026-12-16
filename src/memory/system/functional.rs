use super::*;
use std::io;

struct Functional<'s, 'a> {
    system: &'s mut System<'a>,
}

impl System<'_> {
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
        self.system.storage.invalidate(address.0, bytes.len());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cache::Action;

    fn hierarchy() -> System<'static> {
        let mut network = fabric::Network {
            functional_path: Some(vec![3, 1]),
            ..Default::default()
        };
        network.entries.insert(3, fabric::Receiver::Cache(1));
        network.entries.insert(2, fabric::Receiver::Cache(1));
        network.entries.insert(1, fabric::Receiver::Target(0));
        let mut system = System::new(vec![1, 2, 3]).unwrap().with_network(network);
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

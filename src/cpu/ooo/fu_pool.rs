use super::{IqClass, OutOfOrderConfig, OutOfOrderMetrics};
use std::num::NonZeroUsize;

#[derive(Clone, Copy)]
pub(super) enum MemoryAccess {
    Load,
    Store,
}

#[derive(Default)]
struct Usage {
    memory: usize,
    loads: usize,
    stores: usize,
    unit_wait: bool,
    load_wait: bool,
    store_wait: bool,
}

struct Capability {
    latency: NonZeroUsize,
    pipelined: bool,
}

pub(super) struct FuPool {
    period: u64,
    alu: Capability,
    multiply: Capability,
    divide: Capability,
    alu_busy: Vec<u64>,
    multiply_divide_busy: Vec<u64>,
    divide_busy: Vec<u64>,
    memory_units: NonZeroUsize,
    load_ports: NonZeroUsize,
    store_ports: NonZeroUsize,
    usage: Usage,
}

impl FuPool {
    pub(super) fn new(config: &OutOfOrderConfig, period: u64) -> Self {
        Self {
            period,
            alu: Capability {
                latency: config.alu_latency,
                pipelined: config.alu_pipelined,
            },
            multiply: Capability {
                latency: config.multiply_latency,
                pipelined: config.multiply_pipelined,
            },
            divide: Capability {
                latency: config.divide_latency,
                pipelined: config.divide_pipelined,
            },
            alu_busy: vec![0; config.alu_units.get()],
            multiply_divide_busy: vec![0; config.multiply_divide_units.get()],
            divide_busy: vec![0; config.divide_units.map_or(0, NonZeroUsize::get)],
            memory_units: config.memory_units,
            load_ports: config.cache_load_ports,
            store_ports: config.cache_store_ports,
            usage: Usage::default(),
        }
    }

    pub(super) fn begin_cycle(&mut self) {
        self.usage = Usage::default();
    }

    pub(super) fn load_port_available(&self) -> bool {
        self.usage.loads < self.load_ports.get()
    }

    pub(super) fn store_port_available(&self) -> bool {
        self.usage.stores < self.store_ports.get()
    }

    pub(super) fn use_store_port(&mut self) {
        assert!(self.store_port_available());
        self.usage.stores += 1;
    }

    pub(super) fn reserve_memory_unit(&mut self) -> bool {
        if self.usage.memory >= self.memory_units.get() {
            self.usage.unit_wait = true;
            return false;
        }
        self.usage.memory += 1;
        true
    }

    pub(super) fn release_memory_unit(&mut self) {
        self.usage.memory -= 1;
    }

    pub(super) fn reserve_port(&mut self, access: MemoryAccess) -> bool {
        match access {
            MemoryAccess::Load if self.load_port_available() => self.usage.loads += 1,
            MemoryAccess::Store if self.store_port_available() => self.use_store_port(),
            MemoryAccess::Load => {
                self.usage.load_wait = true;
                return false;
            }
            MemoryAccess::Store => {
                self.usage.store_wait = true;
                return false;
            }
        }
        true
    }

    pub(super) fn record_usage(&self, at: u64, metrics: &mut OutOfOrderMetrics) {
        let occupied = |units: &[u64]| units.iter().filter(|&&until| until > at).count() as u64;
        metrics.alu_unit_cycles += occupied(&self.alu_busy);
        metrics.multiply_divide_unit_cycles +=
            occupied(&self.multiply_divide_busy) + occupied(&self.divide_busy);
        metrics.memory_unit_cycles += self.usage.memory as u64;
        metrics.fu_wait_events += u64::from(self.usage.unit_wait)
            + u64::from(self.usage.load_wait)
            + u64::from(self.usage.store_wait);
    }

    pub(super) fn reserve(&mut self, class: IqClass, at: u64) -> Option<usize> {
        let (units, capability) = match class {
            IqClass::Barrier | IqClass::System => return Some(1),
            IqClass::Alu => (&mut self.alu_busy, &self.alu),
            IqClass::Multiply => (&mut self.multiply_divide_busy, &self.multiply),
            IqClass::Divide if !self.divide_busy.is_empty() => {
                (&mut self.divide_busy, &self.divide)
            }
            IqClass::Divide => (&mut self.multiply_divide_busy, &self.divide),
        };
        let unit = units.iter_mut().find(|busy| **busy <= at)?;
        let latency = capability.latency.get();
        let interval = if capability.pipelined {
            1
        } else {
            latency as u64
        };
        *unit = at.saturating_add(self.period.saturating_mul(interval));
        Some(latency)
    }

    pub(super) fn idle(&self, at: u64) -> bool {
        self.alu_busy
            .iter()
            .chain(&self.multiply_divide_busy)
            .chain(&self.divide_busy)
            .all(|&busy| busy <= at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_issue_counts_units_before_cache_ports() {
        let config = OutOfOrderConfig {
            issue_to_execute_delay: 1,
            memory_units: NonZeroUsize::MIN,
            cache_store_ports: NonZeroUsize::MIN,
            ..OutOfOrderConfig::minimal()
        };
        let mut pool = FuPool::new(&config, 1);
        let mut metrics = OutOfOrderMetrics::default();
        assert!(pool.reserve_memory_unit());
        assert!(!pool.reserve_memory_unit());
        assert!(pool.store_port_available());
        pool.record_usage(0, &mut metrics);
        pool.begin_cycle();
        pool.use_store_port();
        assert!(!pool.reserve_port(MemoryAccess::Store));
        assert!(pool.reserve_port(MemoryAccess::Load));
        pool.record_usage(1, &mut metrics);
        assert_eq!(metrics.memory_unit_cycles, 1);
    }

    #[test]
    fn rejected_load_leaves_room_for_local_execution_and_a_store() {
        let config = OutOfOrderConfig {
            memory_units: 3.try_into().unwrap(),
            cache_load_ports: NonZeroUsize::MIN,
            cache_store_ports: NonZeroUsize::MIN,
            ..OutOfOrderConfig::minimal()
        };
        let mut pool = FuPool::new(&config, 1);
        assert!(pool.reserve_memory_unit());
        assert!(pool.reserve_port(MemoryAccess::Load));
        assert!(pool.reserve_memory_unit());
        assert!(!pool.reserve_port(MemoryAccess::Load));
        pool.release_memory_unit();
        assert!(pool.reserve_memory_unit());
        assert!(pool.reserve_memory_unit());
        assert!(pool.reserve_port(MemoryAccess::Store));
        assert!(!pool.reserve_memory_unit());
        pool.begin_cycle();
        assert!(pool.reserve_port(MemoryAccess::Load));
        assert!(pool.reserve_port(MemoryAccess::Store));
    }

    #[test]
    fn shared_multiplier_releases_by_initiation_interval() {
        let config = OutOfOrderConfig {
            multiply_latency: 3.try_into().unwrap(),
            divide_latency: 5.try_into().unwrap(),
            ..OutOfOrderConfig::minimal()
        };
        let mut pool = FuPool::new(&config, 4);
        assert_eq!(pool.reserve(IqClass::Multiply, 8), Some(3));
        assert_eq!(pool.reserve(IqClass::Divide, 11), None);
        assert_eq!(pool.reserve(IqClass::Divide, 12), Some(5));
        assert_eq!(pool.reserve(IqClass::Alu, 12), Some(1));
        assert_eq!(pool.reserve(IqClass::Multiply, 31), None);
        assert!(pool.idle(32));
        assert_eq!(pool.reserve(IqClass::Multiply, 32), Some(3));
    }
}

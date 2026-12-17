use super::super::scheduler::SchedulerPolicy;
use super::ResponseLatency;
use crate::clock::{Tick, ticks_from_picoseconds};
use std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControllerSettings {
    pub read_buffer: NonZeroUsize,
    pub write_buffer: NonZeroUsize,
    pub write_low_threshold: NonZeroUsize,
    pub write_high_threshold: NonZeroUsize,
    pub min_reads_per_switch: usize,
    pub min_writes_per_switch: usize,
    pub max_parent_requests: NonZeroUsize,
    #[serde(default)]
    pub scheduler: SchedulerPolicy,
    pub frontend_latency: Tick,
    pub backend_latency: Tick,
}

impl ControllerSettings {
    pub fn gem5_defaults(ticks_per_second: u64) -> Result<Self, String> {
        const READ_BUFFER_SIZE: usize = 64;
        const WRITE_BUFFER_SIZE: usize = 128;
        const WRITE_LOW_THRESHOLD: usize = WRITE_BUFFER_SIZE * 50 / 100;
        const WRITE_HIGH_THRESHOLD: usize = WRITE_BUFFER_SIZE * 85 / 100;

        let latency = |name: &str| {
            ticks_from_picoseconds(10_000, ticks_per_second).map_err(|error| {
                format!("DRAM {name} latency at {ticks_per_second} ticks/s: {error:?}")
            })
        };
        let settings = Self {
            read_buffer: NonZeroUsize::new(READ_BUFFER_SIZE).expect("preset read buffer"),
            write_buffer: NonZeroUsize::new(WRITE_BUFFER_SIZE).expect("preset write buffer"),
            write_low_threshold: NonZeroUsize::new(WRITE_LOW_THRESHOLD)
                .expect("preset write low threshold"),
            write_high_threshold: NonZeroUsize::new(WRITE_HIGH_THRESHOLD)
                .expect("preset write high threshold"),
            min_reads_per_switch: 16,
            min_writes_per_switch: 16,
            max_parent_requests: NonZeroUsize::new(READ_BUFFER_SIZE + WRITE_BUFFER_SIZE)
                .expect("preset parent bound"),
            scheduler: SchedulerPolicy::Frfcfs,
            frontend_latency: latency("frontend")?,
            backend_latency: latency("backend")?,
        };
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.write_low_threshold.get() >= self.write_buffer.get() {
            return Err(format!(
                "DRAM write low threshold {} must be below write buffer {}",
                self.write_low_threshold, self.write_buffer
            ));
        }
        if self.write_high_threshold.get() < self.write_low_threshold.get() {
            return Err(format!(
                "DRAM write high threshold {} must not be below low threshold {}",
                self.write_high_threshold, self.write_low_threshold
            ));
        }
        if self.write_high_threshold.get() > self.write_buffer.get() {
            return Err(format!(
                "DRAM write high threshold {} must not exceed write buffer {}",
                self.write_high_threshold, self.write_buffer
            ));
        }
        ResponseLatency::new(self)?;
        Ok(())
    }
}

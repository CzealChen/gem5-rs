//! Assemble immutable board configurations and run fresh simulator instances.

mod checkpoint;
mod graph;
pub(crate) mod performance;

mod run;
mod session;
pub use session::{Outcome, Simulation};

const DEFAULT_DRAIN_EVENTS: u64 = 1_000_000;

use graph::{Graph, Plan};
use snafu::Snafu;

#[derive(Debug, Snafu)]
#[snafu(visibility(pub(super)))]
pub enum ConfigError {
    #[snafu(display("{message}"))]
    Topology { message: String },
    #[snafu(display("{location}: {source}"))]
    Context {
        location: String,
        source: Box<ConfigError>,
    },
    #[snafu(display("{location}: {source}"))]
    Decode {
        location: String,
        source: serde_json::Error,
    },
    #[snafu(display("{location}: {source}"))]
    Image {
        location: String,
        source: crate::elf::ElfError,
    },
}
impl From<String> for ConfigError {
    fn from(message: String) -> Self {
        Self::Topology { message }
    }
}
impl From<&str> for ConfigError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

#[derive(Debug, Snafu)]
pub enum RunError {
    #[snafu(display("{message}"))]
    Simulation { message: String },
    #[snafu(display("{location}: {source}"))]
    Engine {
        location: String,
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[snafu(display("encoding simulation result: {source}"))]
    Encode { source: serde_json::Error },
}
impl From<String> for RunError {
    fn from(message: String) -> Self {
        Self::Simulation { message }
    }
}

pub struct Configuration {
    plan: std::sync::Arc<Plan>,
    snapshot: String,
    identity: [u8; 32],
    boot: Option<std::sync::Arc<p6::Boot>>,
}

impl Configuration {
    pub fn build(json: &str) -> Result<Self, ConfigError> {
        let graph = Graph::parse(json)?;
        let plan = graph.plan()?;
        let snapshot = graph.snapshot(&plan)?;
        Ok(Self {
            boot: None,
            plan: plan.into(),
            identity: graph.identity(&snapshot),
            snapshot,
        })
    }
    pub fn snapshot(&self) -> &str {
        &self.snapshot
    }
    pub fn run(&self, events: u64) -> Result<String, RunError> {
        self.run_with_options(events, u64::MAX, true)
    }
    pub fn run_with_options(
        &self,
        events: u64,
        ticks: u64,
        trace: bool,
    ) -> Result<String, RunError> {
        self.run_with_drain_budget(events, ticks, trace, DEFAULT_DRAIN_EVENTS)
    }
    pub fn run_with_drain_budget(
        &self,
        events: u64,
        ticks: u64,
        trace: bool,
        drain_events: u64,
    ) -> Result<String, RunError> {
        run::run(
            &self.plan,
            events,
            ticks,
            trace,
            drain_events,
            self.boot
                .as_deref()
                .map(|boot| p6::Execution { boot, serial: None }),
        )
    }
}

pub fn validate(graph: &str) -> Result<(), ConfigError> {
    Configuration::build(graph).map(drop)
}

pub fn run(graph: &str, events: u64) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    Ok(Configuration::build(graph)?.run(events)?)
}

#[cfg(test)]
mod tests;

pub mod p6;

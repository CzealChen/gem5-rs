use super::{Configuration, RunError, graph::MountTarget, run};
use crate::{clock::Tick, memory::RunLimits};
use std::{
    sync::mpsc::{self, SyncSender},
    thread::{Builder, JoinHandle},
};

#[derive(Debug)]
pub enum Outcome {
    Paused { events: u64, tick: Tick },
    Finished(String),
}

enum Command {
    Advance(RunLimits, SyncSender<Result<Outcome, RunError>>),
    Checkpoint(SyncSender<Result<Vec<u8>, RunError>>),
}

pub struct Simulation {
    commands: Option<SyncSender<Command>>,
    worker: Option<JoinHandle<()>>,
    paused: Option<Tick>,
}

impl Configuration {
    pub fn start(&self, trace: bool, drain_events: u64) -> Result<Simulation, RunError> {
        self.spawn(trace, drain_events, None)
    }

    pub fn restore(&self, bytes: &[u8]) -> Result<Simulation, RunError> {
        let state = super::checkpoint::decode(&self.identity, bytes)?;
        let tick = state.tick;
        let mut simulation = self.spawn(state.trace, state.drain_budget, Some(state))?;
        if !matches!(simulation.advance(0, tick)?, Outcome::Paused {tick: at,..} if at == tick) {
            return Err("checkpoint did not resume at saved boundary"
                .to_string()
                .into());
        }
        Ok(simulation)
    }

    fn spawn(
        &self,
        trace: bool,
        drain_events: u64,
        restored: Option<crate::memory::SystemState>,
    ) -> Result<Simulation, RunError> {
        let identity = self.identity;
        if self.plan.routes.iter().any(|route| {
            matches!(
                route.target,
                MountTarget::Timer {
                    clock: crate::timer::ClockConfig::Wall { .. },
                    ..
                }
            )
        }) {
            return Err("resumable simulations require simulated time"
                .to_string()
                .into());
        }
        let plan = self.plan.clone();
        let (commands, requests) = mpsc::sync_channel::<Command>(0);
        let worker = Builder::new()
            .name("gem5rs".into())
            .spawn(move || {
                let Ok(Command::Advance(first, mut reply)) = requests.recv() else {
                    return;
                };
                let result = run::execute(
                    &plan,
                    first,
                    trace,
                    drain_events,
                    None,
                    restored,
                    |events, tick, machine| {
                        reply
                            .send(Ok(Outcome::Paused { events, tick }))
                            .map_err(|_| "simulation cancelled")?;
                        loop {
                            match requests.recv().map_err(|_| "simulation cancelled")? {
                                Command::Advance(limits, next) => {
                                    reply = next;
                                    return Ok(Some(limits));
                                }
                                Command::Checkpoint(answer) => {
                                    let state = machine
                                        .save(events, tick)
                                        .map_err(RunError::from)
                                        .and_then(|state| {
                                            super::checkpoint::encode(&identity, &state)
                                        });
                                    answer.send(state).map_err(|_| "simulation cancelled")?;
                                }
                            }
                        }
                    },
                );
                let _ = reply.send(result.map(Outcome::Finished));
            })
            .map_err(|e| RunError::from(e.to_string()))?;
        Ok(Simulation {
            commands: Some(commands),
            worker: Some(worker),
            paused: None,
        })
    }
}

impl Simulation {
    pub fn checkpoint(&self) -> Result<Vec<u8>, RunError> {
        let commands = self
            .commands
            .as_ref()
            .filter(|_| self.paused.is_some())
            .ok_or_else(|| "checkpoint requires a paused simulation".to_string())?;
        let (reply, answer) = mpsc::sync_channel(0);
        commands
            .send(Command::Checkpoint(reply))
            .map_err(|_| "simulation worker stopped".to_string())?;
        answer
            .recv()
            .map_err(|_| "simulation worker stopped".to_string())?
    }

    pub fn advance(&mut self, events: u64, until: Tick) -> Result<Outcome, RunError> {
        let commands = self
            .commands
            .as_ref()
            .ok_or_else(|| "simulation already finished".to_string())?;
        if self.paused.is_some_and(|tick| until < tick) {
            return Err("cannot resume before pause tick".to_string().into());
        }
        let (reply, answer) = mpsc::sync_channel(0);
        let result = commands
            .send(Command::Advance(
                RunLimits {
                    events,
                    ticks: until.0,
                },
                reply,
            ))
            .map_err(|_| "simulation worker stopped".to_string())
            .and_then(|()| {
                answer
                    .recv()
                    .map_err(|_| "simulation worker stopped".to_string())
            })
            .map_err(RunError::from)
            .and_then(|r| r);
        if let Ok(Outcome::Paused { tick, .. }) = result {
            self.paused = Some(tick);
        } else {
            self.close();
        }
        result
    }

    pub fn close(&mut self) {
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Simulation {
    fn drop(&mut self) {
        self.close();
    }
}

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

type Command = (RunLimits, SyncSender<Result<Outcome, RunError>>);

pub struct Simulation {
    commands: Option<SyncSender<Command>>,
    worker: Option<JoinHandle<()>>,
    tick: Tick,
}

impl Configuration {
    pub fn start(&self, trace: bool, drain_events: u64) -> Result<Simulation, RunError> {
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
                let Ok((first, mut reply)) = requests.recv() else {
                    return;
                };
                let result =
                    run::execute(&plan, first, trace, drain_events, None, |events, tick| {
                        reply
                            .send(Ok(Outcome::Paused { events, tick }))
                            .map_err(|_| "simulation cancelled")?;
                        let (limits, next) = requests.recv().map_err(|_| "simulation cancelled")?;
                        reply = next;
                        Ok(Some(limits))
                    });
                let _ = reply.send(result.map(Outcome::Finished));
            })
            .map_err(|e| RunError::from(e.to_string()))?;
        Ok(Simulation {
            commands: Some(commands),
            worker: Some(worker),
            tick: Tick(0),
        })
    }
}

impl Simulation {
    pub fn advance(&mut self, events: u64, until: Tick) -> Result<Outcome, RunError> {
        let commands = self
            .commands
            .as_ref()
            .ok_or_else(|| "simulation already finished".to_string())?;
        if until < self.tick {
            return Err("cannot resume before pause tick".to_string().into());
        }
        let (reply, answer) = mpsc::sync_channel(0);
        let result = commands
            .send((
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
            self.tick = tick;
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

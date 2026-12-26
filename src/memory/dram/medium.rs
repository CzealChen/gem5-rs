use super::config::{Bank, Config, RankSlot};
use super::controller::Statistics;
use super::power::PowerModel;
use super::refresh::Refresh;
#[cfg(test)]
use super::timing::PreparedCommand;
use super::timing::{Burst, Device, PreparedCommands};
use crate::clock::Tick;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum PowerState {
    #[default]
    Awake,
    ActivePowerdown,
    PrechargePowerdown,
    SelfRefresh,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct RankState {
    refresh: Refresh,
    power: PowerState,
    power_tick: Tick,
}

pub(super) struct Medium {
    device: Device,
    ranks: Vec<RankState>,
    tck: Tick,
    t_xp: Tick,
    t_xs: Tick,
    powerdown: bool,
    power: PowerModel,
}

impl Medium {
    pub(super) fn new(config: &Config, start_tick: Tick) -> Result<Self, String> {
        let snapshot = config.snapshot();
        let timing = snapshot.timing;
        let mut device = Device::new(config);
        device.start_energy(start_tick);
        let total_ranks = snapshot.geometry.ranks_per_channel * snapshot.geometry.channels;
        let ranks = (0..total_ranks)
            .map(|_| {
                Ok(RankState {
                    refresh: Refresh::new(start_tick, &timing)?,
                    power: PowerState::Awake,
                    power_tick: Tick(0),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let power = PowerModel::new(snapshot.power, timing, snapshot.ticks_per_second);
        Ok(Self {
            device,
            ranks,
            power,
            tck: timing.tck,
            t_xp: timing.t_xp,
            t_xs: timing.t_xs,
            powerdown: snapshot.enable_dram_powerdown,
        })
    }

    pub(super) fn save(&self) -> (Device, Vec<RankState>) {
        (self.device.clone(), self.ranks.clone())
    }

    pub(super) fn restore(
        &mut self,
        device: Device,
        ranks: Vec<RankState>,
        restore_contents: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        self.device.validate_checkpoint(&device)?;
        if ranks.len() != self.ranks.len() {
            return Err("DRAM rank state count mismatch".into());
        }
        if ranks.iter().any(|rank| {
            !rank.refresh.is_idle() || (!self.powerdown && rank.power != PowerState::Awake)
        }) {
            return Err("invalid drained DRAM rank state".into());
        }
        restore_contents()?;
        self.device = device;
        self.ranks = ranks;
        Ok(())
    }

    pub(super) fn device(&self) -> &Device {
        &self.device
    }

    #[cfg(test)]
    pub(super) fn device_mut(&mut self) -> &mut Device {
        &mut self.device
    }

    pub(super) fn prepare_burst(
        &mut self,
        burst: Burst,
        tick: Tick,
        min_column: Tick,
        more_hits: bool,
        conflict: bool,
    ) -> Result<PreparedCommands<'_>, String> {
        let auto_precharge = self
            .device
            .auto_precharge_after(burst, more_hits, conflict)
            .map_err(|error| format!("DRAM page policy failed: {error:?}"))?;
        self.device
            .prepare_burst_with(burst, tick, min_column, auto_precharge)
            .map_err(|error| format!("DRAM burst preparation failed: {error:?}"))
    }

    pub(super) fn available(&self, bank: Bank) -> bool {
        self.ranks[self.device.rank_of(bank).index()]
            .refresh
            .is_idle()
    }

    pub(super) fn sleeping(&self) -> bool {
        self.ranks.iter().any(|r| r.power != PowerState::Awake)
    }

    pub(super) fn pending(&self) -> usize {
        self.ranks.iter().map(|r| r.refresh.pending()).sum()
    }

    pub(super) fn next_wake(&self) -> Option<Tick> {
        self.ranks
            .iter()
            .filter(|r| r.power != PowerState::SelfRefresh)
            .filter_map(|r| r.refresh.event_at())
            .min()
    }

    pub(super) fn advance(&mut self, now: Tick, stats: &mut Statistics) {
        self.device.advance(now);
        self.power.update(stats, self.device.power_usage());
    }

    fn wake_rank(&mut self, rank: usize, tick: Tick, stats: &mut Statistics) -> Result<(), String> {
        let state = self.ranks[rank].power;
        if state == PowerState::Awake {
            return Ok(());
        }
        let delay = if state == PowerState::SelfRefresh {
            self.t_xs
        } else {
            self.t_xp
        };
        let wake_allowed = self.ranks[rank]
            .power_tick
            .0
            .checked_add(self.tck.0)
            .map(Tick)
            .ok_or_else(|| format!("DRAM wake-up tick overflow at rank {rank}"))?;
        let wake_tick = Tick(tick.0.max(wake_allowed.0));
        self.device
            .wake_rank(RankSlot(rank as u32), wake_tick, delay)
            .map_err(|error| format!("DRAM wake timing failed: {error:?}"))?;
        let elapsed = wake_tick
            .0
            .checked_sub(self.ranks[rank].power_tick.0)
            .ok_or_else(|| format!("DRAM low-power duration underflow at rank {rank}"))?;
        match state {
            PowerState::Awake => unreachable!(),
            PowerState::ActivePowerdown => stats.active_powerdown_ticks += elapsed,
            PowerState::PrechargePowerdown => {
                stats.precharge_powerdown_ticks += elapsed;
            }
            PowerState::SelfRefresh => {
                stats.self_refresh_ticks += elapsed;
                self.ranks[rank].refresh.restore_idle(wake_tick);
            }
        }
        self.ranks[rank].power = PowerState::Awake;
        self.ranks[rank].power_tick = wake_tick;
        self.device
            .resume_energy_rank(RankSlot(rank as u32), wake_tick);
        Ok(())
    }

    pub(super) fn sleep_ranks(&mut self, tick: Tick) -> Result<(), String> {
        if !self.powerdown {
            return Ok(());
        }
        for rank in 0..self.ranks.len() {
            if self.ranks[rank].power != PowerState::Awake {
                continue;
            }
            let open = self
                .device
                .rank_has_open_bank(RankSlot(rank as u32))
                .map_err(|error| format!("DRAM power state rank lookup failed: {error:?}"))?;
            self.ranks[rank].power = if open {
                PowerState::ActivePowerdown
            } else {
                PowerState::PrechargePowerdown
            };
            self.ranks[rank].power_tick = tick;
            self.device.pause_energy_rank(RankSlot(rank as u32), tick);
        }
        Ok(())
    }

    pub(super) fn maintain(
        &mut self,
        tick: Tick,
        global_idle: bool,
        has_work: impl Fn(&Device, usize) -> bool,
        stats: &mut Statistics,
        #[cfg(test)] commands: &mut Vec<PreparedCommand>,
    ) -> Result<Vec<usize>, String> {
        let mut resumed = Vec::new();
        if self.powerdown {
            for rank in 0..self.ranks.len() {
                if self.ranks[rank].power != PowerState::Awake && has_work(&self.device, rank) {
                    self.wake_rank(rank, tick, stats)?;
                }
            }
            if global_idle {
                for rank in 0..self.ranks.len() {
                    if self.ranks[rank].power == PowerState::PrechargePowerdown
                        && self.ranks[rank].refresh.is_idle()
                        && self.ranks[rank]
                            .refresh
                            .event_at()
                            .is_some_and(|at| at.0 <= tick.0)
                    {
                        let elapsed = tick
                            .0
                            .checked_sub(self.ranks[rank].power_tick.0)
                            .ok_or_else(|| {
                                format!("DRAM low-power duration underflow at rank {rank}")
                            })?;
                        stats.precharge_powerdown_ticks += elapsed;
                        self.ranks[rank].power = PowerState::SelfRefresh;
                        self.ranks[rank].power_tick = tick;
                    }
                }
            }
            for rank in 0..self.ranks.len() {
                if !matches!(
                    self.ranks[rank].power,
                    PowerState::Awake | PowerState::SelfRefresh
                ) && self.ranks[rank]
                    .refresh
                    .event_at()
                    .is_some_and(|at| at.0 <= tick.0)
                {
                    self.wake_rank(rank, tick, stats)?;
                }
            }
        }
        for rank in 0..self.ranks.len() {
            if self.ranks[rank].power != PowerState::SelfRefresh {
                self.ranks[rank].refresh.prepare_if_due(tick);
            }
        }
        for rank in 0..self.ranks.len() {
            if let Some(due) = self.ranks[rank].refresh.waiting_to_start() {
                let plan = self
                    .device
                    .prepare_refresh_rank(tick, RankSlot(rank as u32))
                    .map_err(|error| format!("DRAM refresh preparation failed: {error:?}"))?;
                let next_refresh = self.ranks[rank]
                    .refresh
                    .started(due, plan.completion_at())?;
                stats.refreshes += 1;
                stats.refresh_ticks += plan.completion_at().0 - due.0;
                #[cfg(test)]
                commands.extend(plan.commands());
                plan.commit();
                self.ranks[rank].refresh = next_refresh;
            } else if self.ranks[rank].refresh.finish_if_done(tick) {
                let channel = self.device.channel_of_rank(RankSlot(rank as u32));
                resumed.push(channel);
            }
        }
        Ok(resumed)
    }
}

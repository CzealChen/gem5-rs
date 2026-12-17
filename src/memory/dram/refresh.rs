use super::config::Timing;
use crate::clock::Tick;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Phase {
    Idle { next_prepare: Tick },
    Preparing { due: Tick },
    Running { next_prepare: Tick, done_at: Tick },
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct Refresh {
    t_refi: Tick,
    t_rp: Tick,
    phase: Phase,
}

impl Refresh {
    pub(super) fn restore_idle(&mut self, next_prepare: Tick) {
        self.phase = Phase::Idle { next_prepare };
    }

    pub(crate) fn new(start: Tick, timing: &Timing) -> Result<Self, String> {
        let next_prepare = start
            .0
            .checked_add(timing.t_refi.0)
            .and_then(|tick| tick.checked_sub(timing.t_rp.0))
            .map(Tick)
            .ok_or_else(|| format!("DRAM first refresh preparation overflow at {}", start.0))?;
        Ok(Self {
            t_refi: timing.t_refi,
            t_rp: timing.t_rp,
            phase: Phase::Idle { next_prepare },
        })
    }

    pub(crate) fn event_at(&self) -> Option<Tick> {
        match self.phase {
            Phase::Idle { next_prepare } => Some(next_prepare),
            Phase::Preparing { .. } => None,
            Phase::Running { done_at, .. } => Some(done_at),
        }
    }

    pub(crate) fn pending(&self) -> usize {
        match self.phase {
            Phase::Idle { .. } => 0,
            Phase::Preparing { .. } | Phase::Running { .. } => 1,
        }
    }

    pub(crate) fn is_idle(&self) -> bool {
        matches!(self.phase, Phase::Idle { .. })
    }

    pub(crate) fn prepare_if_due(&mut self, tick: Tick) {
        if let Phase::Idle { next_prepare } = self.phase
            && tick.0 >= next_prepare.0
        {
            self.phase = Phase::Preparing { due: next_prepare };
        }
    }

    pub(crate) fn waiting_to_start(&self) -> Option<Tick> {
        match self.phase {
            Phase::Preparing { due } => Some(due),
            _ => None,
        }
    }

    pub(crate) fn started(self, due: Tick, done_at: Tick) -> Result<Self, String> {
        let next_due = due
            .0
            .checked_add(self.t_refi.0)
            .ok_or_else(|| format!("DRAM next refresh due overflow from {}", due.0))?;
        if next_due < done_at.0 {
            return Err(format!(
                "DRAM refresh completion at {} is past next due {next_due}",
                done_at.0
            ));
        }
        let next_prepare = next_due
            .checked_sub(self.t_rp.0)
            .map(Tick)
            .ok_or_else(|| format!("DRAM next refresh preparation overflow from {}", due.0))?;
        Ok(Self {
            t_refi: self.t_refi,
            t_rp: self.t_rp,
            phase: Phase::Running {
                next_prepare,
                done_at,
            },
        })
    }

    pub(crate) fn finish_if_done(&mut self, tick: Tick) -> bool {
        if let Phase::Running {
            next_prepare,
            done_at,
        } = self.phase
            && tick.0 >= done_at.0
        {
            self.phase = Phase::Idle { next_prepare };
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::PhysicalAddress;

    #[test]
    fn refresh_rejects_completion_beyond_the_next_refresh_window() {
        let timing = super::super::config::Config::ddr4_2400_8x8(
            PhysicalAddress(0)..PhysicalAddress(1 << 20),
            1_000_000_000_000,
        )
        .unwrap()
        .snapshot()
        .timing;
        let mut refresh = Refresh::new(Tick(0), &timing).unwrap();
        let due = Tick(timing.t_refi.0 - timing.t_rp.0);
        refresh.prepare_if_due(due);
        let done_at = Tick(due.0 + timing.t_refi.0 + 1);
        assert!(
            refresh.started(due, done_at).is_err(),
            "refresh completion past the next due tick must be rejected"
        );
    }
}

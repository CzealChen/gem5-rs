use super::config::Timing;
use crate::clock::Tick;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Idle { next_prepare: Tick },
    Preparing { due: Tick },
    Running { next_prepare: Tick, done_at: Tick },
}

#[derive(Clone, Copy, Debug)]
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
        let next_prepare = due
            .0
            .checked_add(self.t_refi.0)
            .and_then(|tick| tick.checked_sub(self.t_rp.0))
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

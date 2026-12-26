use super::stages::TimeBuffer;
use super::*;

#[derive(Default)]
struct Returns {
    delayed: TimeBuffer<usize>,
    count: usize,
}

impl Returns {
    fn hold(&mut self, until: u64, count: usize) {
        if count == 0 {
            return;
        }
        self.count += count;
        if let Some(n) = self.delayed.last_at(until) {
            *n += count;
        } else {
            self.delayed.send(until, count);
        }
    }

    fn advance(&mut self, at: u64) {
        while let Some(count) = self.delayed.pop_ready(at) {
            self.count -= count;
        }
    }
}

pub(super) struct Usage {
    rob: usize,
    iq: usize,
    lq: usize,
    sq: usize,
}

#[derive(Default)]
pub(super) struct Feedback {
    rob: Returns,
    iq: Returns,
    lq: Returns,
    sq: Returns,
    retired_loads: Returns,
}

impl Feedback {
    pub(super) fn is_empty(&self) -> bool {
        self.rob.count + self.iq.count + self.lq.count + self.sq.count + self.retired_loads.count
            == 0
    }
}

impl OutOfOrderCore {
    pub(super) fn after(&self, at: u64, cycles: usize) -> u64 {
        at.saturating_add(self.cycle.period().0.saturating_mul(cycles as u64))
    }

    pub(super) fn load_queue_used(&self) -> usize {
        self.lsq.len_loads()
            + self.feedback.retired_loads.count
            + self.queued_memory(MemoryKind::Load)
    }

    pub(super) fn iq_used(&self) -> usize {
        self.iq.len() + self.lsq.iq_occupancy() + self.dispatch_queue.len()
    }

    pub(super) fn rename_rob(&self) -> usize {
        self.rob.slots_used() + self.feedback.rob.count
    }
    pub(super) fn rename_iq(&self) -> usize {
        self.iq_used() + self.feedback.iq.count
    }
    pub(super) fn rename_lq(&self) -> usize {
        self.load_queue_used() + self.feedback.lq.count
    }
    pub(super) fn rename_sq(&self) -> usize {
        self.store_queue_used() + self.feedback.sq.count
    }

    pub(super) fn advance_feedback(&mut self, at: u64) {
        let fb = &mut self.feedback;
        fb.rob.advance(at);
        fb.iq.advance(at);
        fb.lq.advance(at);
        fb.sq.advance(at);
    }

    pub(super) fn retire_load(&mut self, at: u64) {
        let due = self.after(at, self.config.commit_to_iew_delay);
        self.feedback.retired_loads.hold(due, 1);
    }

    pub(super) fn stage_usage(&self) -> Usage {
        Usage {
            rob: self.rob.slots_used(),
            iq: self.iq_used(),
            lq: self.load_queue_used(),
            sq: self.store_queue_used(),
        }
    }

    pub(super) fn report_releases(&mut self, at: u64, before: Usage) {
        let after = self.stage_usage();
        let commit = self.after(at, self.config.commit_to_rename_delay);
        let iew = self.after(at, self.config.iew_to_rename_delay);
        if commit > at {
            self.feedback.rob.hold(commit, before.rob - after.rob);
        }
        if iew > at {
            self.feedback.iq.hold(iew, before.iq - after.iq);
            self.feedback.lq.hold(iew, before.lq - after.lq);
            self.feedback.sq.hold(iew, before.sq - after.sq);
        }
    }

    pub(super) fn report_store_release(&mut self, at: u64, count: usize) {
        let due = self.after(at, self.config.iew_to_rename_delay);
        if due > at {
            self.feedback.sq.hold(due, count);
        }
    }

    pub(super) fn report_issue_completion(&mut self, at: u64, count: usize) {
        let due = self.after(at, self.config.iew_to_rename_delay);
        if due > at {
            self.feedback.iq.hold(due, count);
        }
    }

    pub(super) fn authorize_loads(&mut self, at: u64) {
        self.feedback.retired_loads.advance(at);
    }
}

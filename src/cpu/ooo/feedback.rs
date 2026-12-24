use super::*;

#[derive(Default)]
struct Returns {
    delayed: VecDeque<(u64, usize)>,
    count: usize,
}

impl Returns {
    fn hold(&mut self, until: u64, count: usize) {
        if count == 0 {
            return;
        }
        self.count += count;
        if let Some((last, n)) = self.delayed.back_mut()
            && *last == until
        {
            *n += count;
        } else {
            self.delayed.push_back((until, count));
        }
    }

    fn advance(&mut self, at: u64) {
        while self.delayed.front().is_some_and(|&(due, _)| due <= at) {
            self.count -= self.delayed.pop_front().unwrap().1;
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
    registers: VecDeque<(u64, usize)>,
    squashed: Vec<usize>,
}

impl Feedback {
    pub(super) fn reset_mappings(&mut self) {
        self.registers.clear();
        self.squashed.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rob.count + self.iq.count + self.lq.count + self.sq.count + self.retired_loads.count
            == 0
            && self.registers.is_empty()
            && self.squashed.is_empty()
    }
}

impl OutOfOrderCore {
    pub(super) fn after(&self, at: u64, cycles: usize) -> u64 {
        at.saturating_add(self.cycle.period().0.saturating_mul(cycles as u64))
    }

    pub(super) fn rob_slots_used(&self) -> usize {
        self.rob.len() + self.reclaim.len() + self.marked_rob.len()
    }

    pub(super) fn marked_head(&self) -> bool {
        self.marked_rob
            .first()
            .is_some_and(|marked| self.rob_order.front().is_none_or(|live| marked < live))
    }

    pub(super) fn rob_head(&self, at: u64) -> Option<u64> {
        self.rob_order
            .front()
            .copied()
            .filter(|_| !self.marked_head())
            .filter(|seq| self.rob[seq].arrives_at <= at)
    }

    pub(super) fn resident_rob(&self, at: u64) -> usize {
        self.rob_order.len()
            - self
                .rob_order
                .iter()
                .rev()
                .take_while(|seq| self.rob[seq].arrives_at > at)
                .count()
            + self
                .reclaim
                .iter()
                .filter(|entry| entry.resident_seq.is_some())
                .count()
            + self.marked_rob.len()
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
        self.rob_slots_used() + self.feedback.rob.count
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

    pub(super) fn return_registers(&mut self, at: u64) {
        while self
            .feedback
            .registers
            .front()
            .is_some_and(|&(due, _)| due <= at)
        {
            let (_, phys) = self.feedback.registers.pop_front().unwrap();
            self.release_phys(phys);
        }
    }

    pub(super) fn retire_mapping(&mut self, at: u64, phys: usize) {
        let delay = self.config.commit_to_rename_delay;
        if delay == 0 {
            self.release_phys(phys);
        } else {
            self.feedback
                .registers
                .push_back((self.after(at, delay), phys));
        }
    }

    pub(super) fn squash_mapping(&mut self, phys: usize) {
        if self.config.commit_to_rename_delay == 0 {
            self.release_phys(phys);
        } else {
            self.feedback.squashed.push(phys);
        }
    }

    pub(super) fn finish_squash(&mut self, at: u64) {
        if self.reclaim.is_empty() && !self.feedback.squashed.is_empty() {
            let due = self.after(at, self.config.commit_to_rename_delay);
            self.feedback
                .registers
                .extend(self.feedback.squashed.drain(..).map(|phys| (due, phys)));
        }
    }

    pub(super) fn retire_load(&mut self, at: u64) {
        let due = self.after(at, self.config.commit_to_iew_delay);
        self.feedback.retired_loads.hold(due, 1);
    }

    pub(super) fn stage_usage(&self) -> Usage {
        Usage {
            rob: self.rob_slots_used(),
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

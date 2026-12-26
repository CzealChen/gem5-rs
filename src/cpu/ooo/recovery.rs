use super::stages::TimeBuffer;
use super::*;

struct Request {
    seq: u64,
    cause: Redirect,
}

struct FetchSquash {
    pc: u64,
    history: HistoryMark,
}

struct IewSquash {
    discarded: std::ops::Range<u64>,
}

#[derive(Default)]
pub(super) struct Recovery {
    requests: TimeBuffer<Request>,
    fetch: TimeBuffer<FetchSquash>,
    decode: TimeBuffer<()>,
    iew: TimeBuffer<IewSquash>,
    rename_until: Option<u64>,
    dispatch_until: Option<u64>,
}

impl Recovery {
    fn consume_block(until: &mut Option<u64>, at: u64) -> bool {
        let blocked = until.is_some();
        if until.is_some_and(|due| due <= at) {
            *until = None;
        }
        blocked
    }

    pub(super) fn is_empty(&self) -> bool {
        self.requests.is_empty()
            && self.fetch.is_empty()
            && self.decode.is_empty()
            && self.iew.is_empty()
            && self.rename_until.is_none()
            && self.dispatch_until.is_none()
    }

    pub(super) fn pending(&self, seq: u64) -> bool {
        self.requests.iter().any(|request| request.seq == seq)
    }
}

pub(super) enum Redirect {
    Branch { target: u64 },
    Replay,
    Trap,
}

impl OutOfOrderCore {
    pub(super) fn redirect(&mut self, seq: u64, cause: Redirect, at: u64) {
        if !self.rob.contains_key(&seq)
            || (self.trap_ready_at.is_some() && !matches!(cause, Redirect::Trap))
        {
            return;
        }
        if matches!(cause, Redirect::Trap) || self.config.iew_to_commit_delay == 0 {
            self.squash(seq, cause, at);
            return;
        }
        let due = self.after(at, self.config.iew_to_commit_delay);
        let requests = &mut self.recovery.requests;
        if let Some(last) = requests.last_at(due) {
            if seq < last.seq || (seq == last.seq && matches!(cause, Redirect::Replay)) {
                *last = Request { seq, cause };
            }
        } else {
            requests.send(due, Request { seq, cause });
        }
    }

    pub(super) fn accept_squash(&mut self, at: u64) -> bool {
        if self.rob.squashing() {
            self.broadcast_rob_squashing(at);
        }
        if self.trap_ready_at.is_some() {
            return false;
        }
        while let Some(request) = self.recovery.requests.pop_ready(at) {
            if self.rob.contains_key(&request.seq) {
                self.squash(request.seq, request.cause, at);
                return true;
            }
        }
        false
    }

    fn broadcast_rob_squashing(&mut self, at: u64) {
        if self.config.commit_to_rename_delay != 0 {
            self.recovery.rename_until = Some(self.after(at, self.config.commit_to_rename_delay));
        }
        if self.config.commit_to_iew_delay != 0 {
            self.recovery.dispatch_until = Some(self.after(at, self.config.commit_to_iew_delay));
        }
    }

    fn squash(&mut self, seq: u64, cause: Redirect, at: u64) {
        self.recovery.requests.retain(|request| request.seq < seq);
        let boundary = &self.rob[&seq];
        if let (Redirect::Branch { target }, Some(training)) = (&cause, boundary.training) {
            self.predictor.redirect_control(
                boundary.fetch_history,
                boundary.pc,
                *target,
                training.taken,
                &Decoded::new(boundary.word),
            );
        } else {
            self.predictor.rewind(boundary.fetch_history);
        }
        let (new_pc, first_invalid) = match cause {
            Redirect::Branch { target } => (target, seq + 1),
            Redirect::Trap => (self.arch.pc, seq),
            Redirect::Replay => (boundary.pc, seq),
        };
        self.broadcast_rob_squashing(at);
        let rename_due = self.after(at, self.config.commit_to_rename_delay);
        let iew_due = self.after(at, self.config.commit_to_iew_delay);
        let signal = IewSquash {
            discarded: first_invalid..self.rob.next_seq(),
        };
        if iew_due == at {
            self.squash_iew(signal);
        } else {
            self.recovery.iew.send(iew_due, signal);
        }
        let keep = |id: u64| id < first_invalid;
        self.executing.retain(|item| keep(item.seq));
        for seq in self.rob.invalidate(first_invalid, at) {
            self.metrics.invalidated += 1;
            if rename_due > at {
                self.rename.squash(seq, Some(rename_due));
            }
        }
        self.metrics.loads_cancelled += self.data_requests.squash(first_invalid, iew_due);
        self.pending_writebacks.retain(|(id, _)| keep(*id));
        self.serial_pending = self.rob.values().any(|entry| entry.serializing);
        let decode_due = self.after(at, self.config.commit_to_decode_delay);
        if decode_due == at {
            self.clear_decode();
        } else {
            self.recovery.decode.send(decode_due, ());
        }
        let due = self.after(at, self.config.commit_to_fetch_delay);
        if due == at {
            self.recovery.fetch.clear();
            self.discard_fetch_pending();
            self.clear_fetch();
            self.fetch_pc = new_pc;
            self.fetch_hold_until = due;
        } else {
            self.recovery.fetch.send(
                due,
                FetchSquash {
                    pc: new_pc,
                    history: self.predictor.history_mark(),
                },
            );
        }
    }

    fn squash_iew(&mut self, signal: IewSquash) {
        let range = signal.discarded;
        let first = self
            .dispatch_queue
            .count_where(|entry| entry.seq() < range.start);
        let last = self
            .dispatch_queue
            .count_where(|entry| entry.seq() < range.end);
        let discarded = if first == 0 && last == self.dispatch_queue.len() {
            self.dispatch_queue.drain()
        } else {
            self.dispatch_queue.drain_range(first..last)
        };
        for entry in discarded {
            self.timing.discarded_fetches += 1;
            self.rename.release_sources(entry.sources());
        }
        self.mem_dep.squash(&range);
        for removal in self.lsq.squash(&range) {
            if removal.unissued {
                self.timing.discarded_fetches += 1;
            }
            self.rename.release_sources(removal.sources);
        }
        for entry in self.iq.squash(&range) {
            self.timing.discarded_fetches += 1;
            self.rename.release_sources(entry.sources);
        }
    }

    pub(super) fn receive_fetch_squash(&mut self, at: u64) {
        while let Some(signal) = self.recovery.fetch.pop_ready(at) {
            if self.recovery.fetch.is_empty() {
                self.predictor.rewind(signal.history);
            }
            self.discard_fetch_pending();
            self.clear_fetch();
            self.fetch_pc = signal.pc;
            self.fetch_hold_until = self.after(at, 1);
        }
    }

    pub(super) fn receive_decode_squash(&mut self, at: u64) -> bool {
        let mut squashed = false;
        while self.recovery.decode.pop_ready(at).is_some() {
            self.clear_decode();
            squashed = true;
        }
        squashed || !self.recovery.decode.is_empty() || !self.recovery.fetch.is_empty()
    }

    pub(super) fn receive_rename_squash(&mut self, at: u64) -> bool {
        self.rename.rollback(at);
        Recovery::consume_block(&mut self.recovery.rename_until, at)
            || !self.recovery.fetch.is_empty()
            || !self.recovery.decode.is_empty()
            || self.rob.squashing()
    }

    pub(super) fn receive_iew_squash(&mut self, at: u64) -> bool {
        while let Some(signal) = self.recovery.iew.pop_ready(at) {
            self.squash_iew(signal);
        }
        Recovery::consume_block(&mut self.recovery.dispatch_until, at)
    }

    pub(super) fn reclaim_step(&mut self) {
        let count = self
            .config
            .squash_width
            .map_or(self.rob.pending_squashes(), NonZeroUsize::get)
            .min(self.rob.pending_squashes());
        self.metrics.squash_cycles += u64::from(count != 0);
        self.metrics.squashed += count as u64;
        for _ in 0..count {
            let seq = self.rob.reclaim().expect("pending squash");
            if self.config.commit_to_rename_delay == 0 {
                self.rename.squash(seq, None);
            }
        }
    }
}

use super::*;

pub(super) struct Squashed {
    pub(super) resident_seq: Option<u64>,
    mapping: Option<(usize, usize, usize)>,
}

pub(super) enum Redirect {
    Branch { target: u64, history: u64 },
    Replay,
    Trap,
}

impl OutOfOrderCore {
    pub(super) fn redirect(&mut self, seq: u64, cause: Redirect, at: u64) {
        let Some(boundary) = self.rob.get(&seq) else {
            return;
        };
        let (new_pc, history, include) = match cause {
            Redirect::Branch { target, history } => (target, history, false),
            Redirect::Trap => (self.arch.pc, self.committed_history, true),
            Redirect::Replay => (boundary.pc, boundary.fetch_history, true),
        };
        self.predictor.restore_history(history);
        self.store_set.squash(seq, include);
        for removal in self.lsq.squash(seq, include) {
            if removal.unissued {
                self.timing.discarded_fetches += 1;
            }
            self.release_sources(removal.sources);
        }
        self.discard_fetch_pending();
        for entry in self.iq.squash(seq, include) {
            self.timing.discarded_fetches += 1;
            self.release_sources(entry.sources);
        }
        for entry in self.dispatch_queue.drain() {
            self.timing.discarded_fetches += 1;
            self.release_sources(entry.sources());
        }
        let keep = |id: u64| id < seq || (!include && id == seq);
        self.completions.retain(|&(_, seq)| keep(seq));
        self.executing.retain(|item| keep(item.seq));
        while let Some(&back) = self.rob_order.back() {
            if keep(back) {
                break;
            }
            self.metrics.invalidated += 1;
            self.rob_order.pop_back();
            let entry = self.rob.remove(&back).expect("ROB order");
            self.reclaim.push_back(Squashed {
                resident_seq: (entry.arrives_at <= at).then_some(back),
                mapping: match (entry.rd_arch, entry.old_phys, entry.rd_phys) {
                    (Some(arch), Some(old), Some(new)) => Some((arch, old, new)),
                    (None, None, None) => None,
                    _ => unreachable!("incomplete rename mapping"),
                },
            });
        }
        self.pending_memory.retain(|&id, memory| {
            let live = keep(memory.seq);
            if !live {
                debug_assert!(matches!(memory.pending.access(), Access::Read { .. }));
                self.metrics.loads_cancelled += 1;
                self.cancelled_requests.insert(id, None);
            }
            live
        });
        self.pending_writebacks.retain(|&(_, id), _| keep(id));
        self.serial_pending = self
            .rob_order
            .iter()
            .any(|seq| self.rob.get(seq).is_some_and(|entry| entry.serializing));
        self.fetch_queue.clear();
        self.decode_queue.clear();
        self.fetch_buffer.clear();
        self.ftq.clear();
        self.fetch_pc = new_pc;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.fetch_lookup_ready = None;
        if matches!(cause, Redirect::Trap) {
            self.fetch_hold_until = 0;
            self.delay_fetch_after_commit(at);
            return;
        }
        let hold = at.saturating_add(
            self.cycle
                .period()
                .0
                .saturating_mul(self.config.iew_to_fetch_delay as u64),
        );
        self.fetch_hold_until = hold;
    }

    pub(super) fn reclaim_step(&mut self) {
        let count = self
            .config
            .squash_width
            .map_or(self.reclaim.len(), NonZeroUsize::get)
            .min(self.reclaim.len());
        self.metrics.squash_cycles += u64::from(count != 0);
        self.metrics.squashed += count as u64;
        for _ in 0..count {
            let entry = self.reclaim.pop_front().expect("pending squash");
            if let Some(seq) = entry.resident_seq {
                let inserted = self.marked_rob.insert(seq);
                debug_assert!(inserted);
            }
            if let Some((arch, old, new)) = entry.mapping {
                debug_assert_eq!(self.rename_map[arch], new);
                self.rename_map[arch] = old;
                self.squash_mapping(new);
            }
        }
    }
}

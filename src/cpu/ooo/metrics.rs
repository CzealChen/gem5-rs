pub(crate) const OOO_BUCKETS: [&str; 10] = [
    "0", "1", "2", "3", "4", "5_8", "9_16", "17_32", "33_64", "65_plus",
];

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct OutOfOrderMetrics {
    pub(super) cycles: u64,
    pub(super) dispatched: u64,
    pub(super) committed: u64,
    pub(super) branch_redirects: u64,
    pub(super) squash_cycles: u64,
    pub(super) trap_wait_cycles: u64,
    pub(super) fetch_trap_wait_cycles: u64,
    pub(super) squashed: u64,
    pub(super) rob_full_cycles: u64,
    pub(super) issue_queue_full_cycles: u64,
    pub(super) load_queue_full_cycles: u64,
    pub(super) store_queue_full_cycles: u64,
    pub(super) physical_register_full_cycles: u64,
    pub(super) fetch_wait_cycles: u64,
    pub(super) fetch_walk_wait_cycles: u64,
    pub(super) fetch_lookup_wait_cycles: u64,
    pub(super) fetch_paused_cycles: u64,
    pub(super) fetch_queue_full_cycles: u64,
    pub(super) serializing_cycles: u64,
    pub(super) fetch_queue_empty_cycles: u64,
    pub(super) issue_idle_cycles: u64,
    pub(super) issue_stalled_cycles: u64,
    pub(super) memory_order_wait_events: u64,
    pub(super) memory_order_violations: u64,
    pub(super) fu_wait_events: u64,
    pub(super) writeback_stalled_cycles: u64,
    pub(super) store_set_predictions: u64,
    pub(super) store_set_wait_events: u64,
    pub(super) store_buffer_wait_events: u64,
    pub(super) load_forwarded: u64,
    pub(super) loads_sent: u64,
    pub(super) loads_completed: u64,
    pub(super) loads_cancelled: u64,
    pub(super) alu_unit_cycles: u64,
    pub(super) multiply_divide_unit_cycles: u64,
    pub(super) memory_unit_cycles: u64,
    pub(super) fetched: u64,
    pub(super) invalidated: u64,
    pub(super) restart_wait_cycles: u64,
    pub(super) decoded: u64,
    pub(super) iew_dispatched: u64,
    pub(super) issued: u64,
    pub(super) writebacks: u64,
    pub(super) decode_blocked_cycles: u64,
    pub(super) dispatch_full_cycles: u64,
    pub(super) commit_wait_cycles: u64,
    pub(super) stores_committed: u64,
    pub(super) store_writes_sent: u64,
    pub(super) store_writes_completed: u64,
    pub(super) rob_occupancy: [u64; OOO_BUCKETS.len()],
    pub(super) issue_queue_occupancy: [u64; OOO_BUCKETS.len()],
    pub(super) load_queue_occupancy: [u64; OOO_BUCKETS.len()],
    pub(super) store_queue_occupancy: [u64; OOO_BUCKETS.len()],
    pub(super) store_buffer_occupancy: [u64; OOO_BUCKETS.len()],
    pub(super) fetch_queue_occupancy: [u64; OOO_BUCKETS.len()],
}

impl OutOfOrderMetrics {
    fn bucket(count: usize) -> usize {
        match count {
            0 => 0,
            1 => 1,
            2 => 2,
            3 => 3,
            4 => 4,
            5..=8 => 5,
            9..=16 => 6,
            17..=32 => 7,
            33..=64 => 8,
            _ => 9,
        }
    }

    pub(super) fn observe(
        &mut self,
        rob: usize,
        issue: usize,
        loads: usize,
        stores: usize,
        store_buffer: usize,
        fetch: usize,
    ) {
        self.rob_occupancy[Self::bucket(rob)] += 1;
        self.issue_queue_occupancy[Self::bucket(issue)] += 1;
        self.load_queue_occupancy[Self::bucket(loads)] += 1;
        self.store_queue_occupancy[Self::bucket(stores)] += 1;
        self.store_buffer_occupancy[Self::bucket(store_buffer)] += 1;
        self.fetch_queue_occupancy[Self::bucket(fetch)] += 1;
    }

    pub(crate) fn counters(&self) -> crate::memory::Counters {
        let mut counters = crate::memory::Counters::new();
        let mut put = |name: &str, value: u64| {
            counters.insert(format!("ooo.{name}"), value);
        };
        put("cycles", self.cycles);
        put("dispatched", self.dispatched);
        put("committed", self.committed);
        put("branch_redirects", self.branch_redirects);
        put("squash_cycles", self.squash_cycles);
        put("trap_wait_cycles", self.trap_wait_cycles);
        put("fetch_trap_wait_cycles", self.fetch_trap_wait_cycles);
        put("squashed", self.squashed);
        put("rob_full_cycles", self.rob_full_cycles);
        put("issue_queue_full_cycles", self.issue_queue_full_cycles);
        put("load_queue_full_cycles", self.load_queue_full_cycles);
        put("store_queue_full_cycles", self.store_queue_full_cycles);
        put(
            "physical_register_full_cycles",
            self.physical_register_full_cycles,
        );
        put("fetch_wait_cycles", self.fetch_wait_cycles);
        put("fetch_walk_wait_cycles", self.fetch_walk_wait_cycles);
        put("fetch_lookup_wait_cycles", self.fetch_lookup_wait_cycles);
        put("fetch_paused_cycles", self.fetch_paused_cycles);
        put("fetch_queue_full_cycles", self.fetch_queue_full_cycles);
        put("serializing_cycles", self.serializing_cycles);
        put("fetch_queue_empty_cycles", self.fetch_queue_empty_cycles);
        put("issue_idle_cycles", self.issue_idle_cycles);
        put("issue_stalled_cycles", self.issue_stalled_cycles);
        put("memory_order_wait_events", self.memory_order_wait_events);
        put("memory_order_violations", self.memory_order_violations);
        put("fu_wait_events", self.fu_wait_events);
        put("writeback_stalled_cycles", self.writeback_stalled_cycles);
        put("store_set_predictions", self.store_set_predictions);
        put("store_set_wait_events", self.store_set_wait_events);
        put("store_buffer_wait_events", self.store_buffer_wait_events);
        put("load_forwarded", self.load_forwarded);
        put("loads_sent", self.loads_sent);
        put("loads_completed", self.loads_completed);
        put("loads_cancelled", self.loads_cancelled);
        put("alu_unit_cycles", self.alu_unit_cycles);
        put(
            "multiply_divide_unit_cycles",
            self.multiply_divide_unit_cycles,
        );
        put("memory_unit_cycles", self.memory_unit_cycles);
        put("fetched", self.fetched);
        put("invalidated", self.invalidated);
        put("restart_wait_cycles", self.restart_wait_cycles);
        put("decoded", self.decoded);
        put("iew_dispatched", self.iew_dispatched);
        put("issued", self.issued);
        put("writebacks", self.writebacks);
        put("decode_blocked_cycles", self.decode_blocked_cycles);
        put("dispatch_full_cycles", self.dispatch_full_cycles);
        put("commit_wait_cycles", self.commit_wait_cycles);
        put("stores_committed", self.stores_committed);
        put("store_writes_sent", self.store_writes_sent);
        put("store_writes_completed", self.store_writes_completed);
        for (name, counts) in [
            ("rob_occupancy", &self.rob_occupancy),
            ("issue_queue_occupancy", &self.issue_queue_occupancy),
            ("load_queue_occupancy", &self.load_queue_occupancy),
            ("store_queue_occupancy", &self.store_queue_occupancy),
            ("store_buffer_occupancy", &self.store_buffer_occupancy),
            ("fetch_queue_occupancy", &self.fetch_queue_occupancy),
        ] {
            for (bucket, value) in OOO_BUCKETS.iter().zip(counts) {
                put(&format!("{name}.{bucket}"), *value);
            }
            put(&format!("{name}_cycles"), self.cycles);
        }
        counters
    }
}

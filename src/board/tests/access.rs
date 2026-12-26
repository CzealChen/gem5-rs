use super::*;
use crate::board::{Configuration, Outcome};
use crate::clock::Tick;

#[test]
fn out_of_order_fetch_retry_only_accepts_live_paths() {
    for (busy, jump) in [(true, false), (false, true), (true, true)] {
        let first = if jump { 0x0200006f } else { 0x13 };
        let mut board = cpu_board(&[
            first, 0x13, 0x13, 0x13, 0x13, 0x13, 0x13, 0x13, 0x20000193, 0x0041b023,
        ]);
        board["nodes"][0]["out_of_order"] = json!({"fetch_width":4,"fetch_buffer_bytes":16});
        if busy {
            board["nodes"][1]["inputs"] = json!(3);
            board["nodes"][1]["priority"] = json!([2, 0, 1]);
            board["nodes"]
                .as_array_mut()
                .unwrap()
                .push(traffic("contender", vec![read(1, 0x130)]));
            board["connections"]
                .as_array_mut()
                .unwrap()
                .push(edge(4, 0, 1, 2));
        }
        let result = run_board(&board, 2000);
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["drain_complete"], true);
        let transactions = result["transactions"].as_array().unwrap();
        let requests: Vec<_> = transactions.iter().filter(|t| t["addr"] == 0x110).collect();
        assert_eq!(requests.len(), 1, "{transactions:?}");
        let request = requests[0];
        assert_eq!(request["accepted_at"].is_null(), busy && jump, "{request}");
        assert_eq!(request["withdrawn_at"].is_number(), busy && jump);
        assert_eq!(
            request["retries"].as_array().unwrap().len(),
            usize::from(busy && !jump)
        );
        assert_eq!(request["delivered_at"].is_number(), !(busy && jump));
        assert_eq!(
            transactions
                .iter()
                .filter(|t| t["addr"] == 0x120 && t["accepted_at"].is_number())
                .count(),
            1
        );
        assert_eq!(result["stats"]["committed"], if jump { 3 } else { 10 });
        if jump && !busy {
            let resumed = drain_and_resume(&board, 14, |stats| {
                assert_eq!(stats["ooo.branch_redirects"], 1);
                assert_eq!(stats["ooo.decoded"], 1);
                assert_eq!(stats["ooo.committed"], 0);
            });
            assert_eq!(resumed["exit_code"], 0);
            assert_eq!(resumed["stats"]["committed"], 3);
        }
    }
}

#[test]
fn out_of_order_fetch_block_stops_at_locked_execute_boundary() {
    let mut board = cpu_board(&[
        0x12800093, 0x30509073, 0x04700093, 0x3b009073, 0x09000093, 0x3a009073, 0x20000193,
        0x00100213, 0x0041b023, 0x13, 0x34102273, 0x0041b023,
    ]);
    board["nodes"][0]["machine_mode"] = json!(true);
    board["nodes"][0]["out_of_order"] = json!({});
    board["nodes"][0]["stack_pointer"] = json!(0x180);
    board["nodes"][1]["ranges"][0]["size_bytes"] = json!(128);
    board["nodes"][2]["size_bytes"] = json!(128);
    let report = run_board(&board, 5000);
    assert_eq!(report["exit_code"], 0x11c);
    assert_eq!(report["drain_complete"], true);
}

#[test]
fn out_of_order_fetch_drains_with_partial_blocks() {
    for (depth, capacity) in [(4, 12), (3, 16), (4, 16), (4, 8)] {
        let mut board = cpu_board(&[0x20000193, 0x02a00213, 0x13, 0x13, 0x0041b023, 0, 0, 0]);
        board["nodes"][0]["out_of_order"] = json!({
            "fetch_width":4, "fetch_depth":depth, "fetch_buffer_bytes":capacity,
            "fetch_queue_entries":1, "fetch_to_decode_delay":2,
            "decode_width":4, "rename_width":4, "dispatch_width":1
        });
        let result = run_board(&board, 2000);
        assert_eq!(result["exit_code"], 42, "{result}");
        assert_eq!(result["drain_complete"], true);
    }
}

#[test]
fn five_stage_rejects_sv39_window_overflow_even_with_a_bounded_bus() {
    let mut board = cpu_board(&[0x20000193, 0x0021b023]);
    board["nodes"][0]["five_stage"] = json!(true);
    board["nodes"][0]["machine_mode"] = json!(true);
    board["nodes"][0]["pipeline_config"] = json!({"fetch_depth":4});
    board["nodes"][1]["capacity"] = json!(2);
    board["nodes"][0]["sv39"] = json!({"walkers":usize::MAX - 4});
    let result = run_board(&board, 1000);
    assert_eq!(result["exit_code"], 0x140);
    assert_eq!(result["drain_complete"], true);
    board["nodes"][0]["sv39"]["walkers"] = json!(usize::MAX - 3);
    let error = validate(&board.to_string()).unwrap_err();
    assert!(
        error.to_string().contains("CPU request window overflow"),
        "{error}"
    );
}

#[test]
fn store_lookup_observes_real_ram_and_keeps_captured_data_after_drain() {
    for partial in [false, true] {
        let mut words = vec![0x30000093, 0x02a00193, 0x0030a023];
        if partial {
            words.extend([0x00700313, 0x006080a3]);
        }
        words.extend([0x0000a203, 0x20000293, 0x0042b023]);
        let mut baseline_load = None;
        for cycles in [0, 1, 4, 40] {
            for capacity in [1, 4, 32] {
                for suspend in [false, true] {
                    let board = graph(
                        vec![
                            json!({"kind":"core","name":"cpu","elf":rv64_elf(&words),"stack_pointer":0x180,"cycle":2,"five_stage":true,
                                "pipeline_config":{"store_capacity":capacity,"store_lookup_cycles":cycles,"fetch_depth":4,"suspend_idle":suspend}}),
                            json!({"kind":"interconnect","name":"bus","inputs":2,"ranges":[{"start":0x100,"size_bytes":128},{"start":0x300,"size_bytes":64},{"start":0x200,"size_bytes":8}],"priority":[0,1]}),
                            json!({"kind":"fixed_ram","name":"code","size_bytes":128,"latency":1,"capacity":2}),
                            json!({"kind":"fixed_ram","name":"data","size_bytes":64,"latency":60,"capacity":1}),
                            json!({"kind":"exit","name":"shutdown","addr":0x200,"width_bytes":8}),
                        ],
                        vec![
                            edge(0, 0, 1, 0),
                            edge(0, 1, 1, 1),
                            edge(1, 0, 2, 0),
                            edge(1, 1, 3, 0),
                            edge(1, 2, 4, 0),
                        ],
                    );
                    let result = run_board(&board, 10000);
                    assert_eq!(result["stop_reason"], "exit", "{result}");
                    assert_eq!(result["exit_code"], if partial { 1834 } else { 42 });
                    assert_eq!(result["drain_complete"], true);
                    let counts = &result["layers"]["cpu/cpu"];
                    assert_eq!(
                        counts["pipeline.store_lookup_wait_cycles"]
                            .as_u64()
                            .unwrap(),
                        counts["pipeline.store_lookup_started"].as_u64().unwrap() * cycles
                    );
                    if partial {
                        assert!(
                            counts["pipeline.store_partial_wait_cycles"]
                                .as_u64()
                                .unwrap()
                                > 0
                        );
                        assert_eq!(counts["pipeline.store_forwarded"], 0);
                    } else {
                        assert_eq!(counts["pipeline.store_lookup_started"], 1);
                        assert_eq!(counts["pipeline.store_lookup_wait_cycles"], cycles);
                        assert_eq!(counts["pipeline.store_forwarded"], 1);
                        let load = result["commits"].as_array().unwrap()[3]["at"]
                            .as_u64()
                            .unwrap();
                        assert_eq!(
                            load,
                            *baseline_load.get_or_insert(load) + 2 * cycles.saturating_sub(1)
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn unreachable_data_ram_faults_before_store_retirement() {
    for (five_stage, capacity, suspend) in [
        (false, 0, false),
        (true, 0, false),
        (true, 4, false),
        (true, 4, true),
    ] {
        let board = graph(
            vec![
                json!({"kind":"core", "name":"cpu", "elf":rv64_elf(&[0x13800093, 0x02a00193, 0x0030a023, 0]),
                    "stack_pointer":0x140, "cycle":2, "five_stage":five_stage,
                    "pipeline_config":{"store_capacity":capacity, "suspend_idle":suspend}}),
                json!({"kind":"interconnect", "name":"instructions", "inputs":1, "capacity":1,
                    "ranges":[{"start":0x100,"size_bytes":64}], "priority":[0]}),
                json!({"kind":"interconnect", "name":"data", "inputs":1, "capacity":1,
                    "ranges":[{"start":0x200,"size_bytes":8}], "priority":[0]}),
                fix_ram("ram"),
                json!({"kind":"exit", "name":"exit", "addr":0x200, "width_bytes":8}),
            ],
            vec![
                edge(0, 0, 1, 0),
                edge(0, 1, 2, 0),
                edge(1, 0, 3, 0),
                edge(2, 0, 4, 0),
            ],
        );
        let result = run_board(&board, 1000);
        assert_eq!(result["stop_reason"], "fault", "{result}");
        assert_eq!(result["failure"], Value::Null);
        assert_eq!(result["fault"]["pc"], 0x108);
        assert_eq!(result["fault"]["addr"], 0x138);
        assert_eq!(result["commits"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn buffered_stores_preserve_ram_and_mmio_results_through_cached_and_uncached_paths() {
    for cached in [false, true] {
        for buffered in [false, true] {
            let mut board = cpu_board(&[
                0x13800093, 0x02a00193, 0x0030a023, 0x0000a203, 0x20000293, 0x0042b023,
            ]);
            board["nodes"][0]["five_stage"] = json!(true);
            board["nodes"][0]["pipeline_config"] =
                json!({"store_capacity":if buffered {4} else {0}, "fetch_depth":4});
            if cached {
                board["nodes"].as_array_mut().unwrap().push(json!({"kind":"cache","name":"data_cache","config":{
                    "read_only":false,"start":0x100,"size_bytes":64,"line_bytes":8,"sets":2,
                    "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]}}));
                board["connections"][1] = edge(0, 1, 4, 0);
                board["connections"]
                    .as_array_mut()
                    .unwrap()
                    .push(edge(4, 0, 1, 1));
            }
            let result = run_board(&board, 10000);
            assert_eq!(result["stop_reason"], "exit");
            assert_eq!(result["exit_code"], 42);
            assert_eq!(result["stats"]["committed"], 6);
            assert_eq!(result["failure"], Value::Null);
            assert_eq!(result["drain_complete"], true);
            assert_eq!(
                result["layers"]["cpu/core"]["pipeline.store_retired"],
                u64::from(buffered)
            );
        }
    }
}

#[test]
fn instruction_fence_retires_before_fetching_mmio_fault() {
    for five_stage in [false, true] {
        let mut board = cpu_board(&[0x0000100f, 0x20000093, 0x00008067]);
        board["nodes"][0]["five_stage"] = json!(five_stage);
        let result = run_board(&board, 1000);
        assert_eq!(result["stop_reason"], "fault");
        assert_eq!(result["fault"]["pc"], 0x200, "{result}");
        assert_eq!(result["commits"].as_array().unwrap().len(), 3);
        assert_eq!(result["exit_code"], Value::Null);
        assert_eq!(result["failure"], Value::Null);
    }
}

fn split_l1_board(words: &[u32], five_stage: bool) -> Value {
    let mut board = cpu_board(words);
    board["nodes"][0]["five_stage"] = json!(five_stage);
    board["nodes"][1]["ranges"][0]["size_bytes"] = json!(256);
    board["nodes"][1]["capacity"] = json!(8);
    board["nodes"][2]["size_bytes"] = json!(256);
    for (name, read_only) in [("instructions", true), ("data", false)] {
        board["nodes"].as_array_mut().unwrap().push(json!({"kind":"cache", "name":name, "config":{
            "read_only":read_only,"start":0x100,"size_bytes":256,"line_bytes":16,"sets":16,
            "lookup_latency":2,"response_latency":1,"bypass_latency":1,"install_latency":1,"observe":[]}}));
    }
    board["connections"][0] = edge(0, 0, 4, 0);
    board["connections"][1] = edge(0, 1, 5, 0);
    board["connections"]
        .as_array_mut()
        .unwrap()
        .extend([edge(4, 0, 1, 0), edge(5, 0, 1, 1)]);
    board
}

fn self_modifying_board(five_stage: bool, buffered: bool, shared: bool) -> Value {
    let mut words = vec![
        0x14000093, 0x03c002ef, 0x02a00337, 0x51330313, 0x0060a023, 0x0000100f, 0x028002ef,
        0x20000093, 0x00a0b023,
    ];
    words.resize(16, 0x13);
    words.extend([0x00100513, 0x00028067]);
    let mut board = split_l1_board(&words, five_stage);
    board["nodes"][0]["stack_pointer"] = json!(0x1f0);
    board["nodes"][0]["pipeline_config"] = json!({"store_capacity":if buffered {4} else {0}});
    if shared {
        let mut l2 = board["nodes"][5].clone();
        l2["name"] = json!("shared");
        board["nodes"].as_array_mut().unwrap().push(l2);
        board["connections"][2] = edge(1, 0, 6, 0);
        board["connections"]
            .as_array_mut()
            .unwrap()
            .push(edge(6, 0, 2, 0));
    }
    board
}

#[test]
fn instruction_fence_suppresses_prefetches_still_waiting_for_tag_lookup() {
    let words = [0x00013183, 0x0000100f, 0x20000093, 0x0030b023];
    for five_stage in [false, true] {
        for (interval, expected) in [(1, 1), (100, 0)] {
            let mut board = split_l1_board(&words, five_stage);
            board["nodes"][0]["stack_pointer"] = json!(0x180);
            let data = &mut board["nodes"][5]["config"];
            data["next_line_prefetch"] = json!(true);
            data["mshrs"] = json!(3);
            data["tag_ports"] = json!({"ports":1,"issue_interval":interval});
            let result = run_board(&board, 10000);
            assert_eq!(result["exit_code"], 0);
            assert_eq!(result["drain_complete"], true);
            assert_eq!(result["caches"]["data"]["tag_accesses"], 18);
            assert_eq!(result["caches"]["data"]["prefetches"], expected);
            assert_eq!(result["caches"]["data"]["fill_bytes"], 16 * (1 + expected));
            assert_eq!(
                result["layers"]["cpu/core"]["instruction_sync_completed"],
                1
            );
        }
    }
}

#[test]
fn instruction_fence_publishes_dirty_code_and_invalidates_hot_fetch_lines() {
    for (five_stage, buffered) in [(false, false), (true, false), (true, true)] {
        for shared in [false, true] {
            let result = run_board(&self_modifying_board(five_stage, buffered, shared), 10000);
            assert_eq!(result["stop_reason"], "exit", "{result}");
            assert_eq!(result["exit_code"], 42, "{result}");
            assert_eq!(result["failure"], Value::Null);
            assert_eq!(result["drain_complete"], true);
        }
    }
}

#[test]
fn store_buffer_reports_partial_wait_occupancy_and_completion_latency() {
    let board = buffered_load_board();
    let result = run_board(&board, 10000);
    assert_eq!(result["exit_code"], 42);
    let stats = &result["layers"]["cpu/core"];
    assert!(
        stats["pipeline.store_partial_wait_cycles"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert_eq!(stats["pipeline.store_completion_ticks"], 30);
    let occupied = stats["pipeline.store_occupancy.1"].as_u64().unwrap();
    assert!(occupied > 0);
    assert_eq!(
        stats["pipeline.store_occupancy.0"].as_u64().unwrap() + occupied,
        stats["pipeline.edges"].as_u64().unwrap()
    );
}

fn add_external_exit(board: &mut Value, at: u64) {
    board["nodes"][1]["inputs"] = json!(3);
    board["nodes"][1]["priority"] = json!([0, 1, 2]);
    let nodes = board["nodes"].as_array_mut().unwrap();
    let source = nodes.len() as u64;
    nodes.push(traffic(
        "stop",
        vec![json!({"kind":"write","at":at,"addr":0x200,"data":vec![0;8]})],
    ));
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(source, 0, 1, 2));
}

#[test]
fn external_exit_drains_accepted_data_without_retiring_the_instruction() {
    for (word, kind) in [(0x0001_3183, "read"), (0x0021_3023, "write")] {
        let mut board = cpu_board(&[word]);
        board["nodes"][0]["stack_pointer"] = json!(0x130);
        add_external_exit(&mut board, 16);
        let result = run_board(&board, 1000);
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["measurement_end"], 17);
        assert_eq!(result["drain_complete"], true);
        let data = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tx| tx["addr"] == 0x130)
            .unwrap();
        assert_eq!(data["kind"], kind, "{result}");
        assert!(data["accepted_at"].as_u64().unwrap() < 17);
        assert!(data["delivered_at"].as_u64().unwrap() > 17);
        assert_eq!(result["stats"]["committed"], 0);
        assert_eq!(result["commits"], json!([]));
    }
}

#[test]
fn external_exit_drains_dirty_code_through_l2_without_retiring_the_fence() {
    for five in [false, true] {
        let mut board = self_modifying_board(five, five, true);
        board["nodes"][5]["config"]["observe"] = json!([0x142]);
        board["nodes"][6]["config"]["sets"] = json!(512);
        board["nodes"][6]["config"]["tag_ports"] = json!({"ports":1,"issue_interval":2});
        add_external_exit(&mut board, 500);
        let config = crate::board::Configuration::build(&board.to_string()).unwrap();
        let truncated: Value = serde_json::from_str(
            &config
                .run_with_drain_budget(10000, u64::MAX, true, 0)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(truncated["exit_code"], 0);
        assert_eq!(truncated["final_tick"], 501);
        assert_eq!(truncated["drain_complete"], false);
        assert_eq!(truncated["outstanding"], 1);
        assert_eq!(truncated["observations"], json!({}));
        let result: Value = serde_json::from_str(&config.run(10000).unwrap()).unwrap();
        assert_eq!(truncated["layers"], result["layers"]);
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["measurement_end"], 501);
        assert_eq!(result["layers"]["cpu/core"]["instruction_syncs"], 1);
        assert_eq!(
            result["layers"]["cpu/core"]["instruction_sync_completed"],
            0
        );
        assert_eq!(result["caches"]["shared"]["writebacks"], 1);
        assert_eq!(result["observations"]["data"], json!([[0x142, 0xa0, 0xa0]]));
        assert!(
            result["commits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["instruction"] != 0x100f)
        );
        assert!(result["final_tick"].as_u64().unwrap() > 501);
        assert_eq!(result["drain_complete"], true);
    }
}

#[test]
fn instruction_sync_remains_outstanding_at_a_hard_budget() {
    let config =
        super::super::Configuration::build(&self_modifying_board(true, true, true).to_string())
            .unwrap();
    let mut interrupted = 0;
    let mut in_flight_write = false;
    let mut lower_write_completed = false;
    for events in 1..600 {
        let result: Value =
            serde_json::from_str(&config.run_with_options(events, u64::MAX, true).unwrap())
                .unwrap();
        if result["stop_reason"] == "exit" {
            break;
        }
        let stats = &result["layers"]["cpu/core"];
        if stats["instruction_syncs"] == 1 && stats["instruction_sync_completed"] == 0 {
            assert_eq!(result["stop_reason"], "event_limit");
            assert!(!result["drain_complete"].as_bool().unwrap());
            assert!(result["outstanding"].as_u64().unwrap() > 0);
            assert!(
                !result["commits"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c["instruction"] == 0x100f)
            );
            in_flight_write |= result["transactions"].as_array().unwrap().iter().any(|tx| {
                tx["kind"] == "write" && tx["source"] != "core" && tx["delivered_at"].is_null()
            });
            lower_write_completed |= result["cache_transfers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tx| tx["kind"] == "write" && tx["source"] == "shared");
            interrupted += 1;
        }
    }
    assert!(interrupted > 3 && in_flight_write && lower_write_completed);
}

#[test]
fn wrong_path_mmio_fetch_is_discarded_without_device_effects() {
    let mut board = cpu_board(&[0x0000006f]);
    let mut elf = rv64_elf(&[0x0000006f]);
    for field in [24, 80] {
        elf[field..field + 8].copy_from_slice(&0x134u64.to_le_bytes());
    }
    board["nodes"][0]["elf"] = json!(elf);
    board["nodes"][0]["stack_pointer"] = json!(0x120);
    board["nodes"][0]["five_stage"] = json!(true);
    board["nodes"][0]["pipeline_config"] = json!({"fetch_depth":4});
    board["nodes"][0]["experiment"] = json!({"tick_femtoseconds":1000,"instruction_budget":5});
    board["nodes"][1]["ranges"][1]["start"] = json!(0x140);
    board["nodes"][3]["addr"] = json!(0x140);
    let result = run_board(&board, 10000);
    assert_eq!(result["stop_reason"], "instruction_limit", "{result}");
    assert_eq!(result["fault"], Value::Null);
    assert_eq!(result["exit_code"], Value::Null);
    assert!(
        result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tx| tx["kind"] == "fetch"
                && tx["addr"] == 0x140
                && tx["fault"] == "InvalidMmioAccess")
    );
    assert!(
        result["layers"]["cpu/core"]["discarded_fetches"]
            .as_u64()
            .unwrap()
            > 0
    );
}

#[test]
fn read_only_cache_and_split_targets_cannot_grant_early_write_retirement() {
    for split in [false, true] {
        let mut board = cpu_board(&[0x30000093, 0x0030b023, 0]);
        board["nodes"][0]["five_stage"] = json!(true);
        board["nodes"][0]["pipeline_config"] = json!({"store_capacity":4});
        board["nodes"][1]["capacity"] = json!(4);
        board["nodes"][1]["ranges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"start":0x300,"size_bytes":if split {4} else {64}}));
        let mut ram = fix_ram("data");
        ram["size_bytes"] = json!(if split { 4 } else { 64 });
        board["nodes"].as_array_mut().unwrap().push(ram);
        if split {
            let mut ram = fix_ram("adjacent");
            ram["size_bytes"] = json!(4);
            board["nodes"].as_array_mut().unwrap().push(ram);
            board["nodes"][1]["ranges"]
                .as_array_mut()
                .unwrap()
                .push(json!({"start":0x304,"size_bytes":4}));
            board["connections"]
                .as_array_mut()
                .unwrap()
                .extend([edge(1, 2, 4, 0), edge(1, 3, 5, 0)]);
        } else {
            board["nodes"].as_array_mut().unwrap().push(json!({"kind":"cache","name":"readonly","config":{
                "read_only":true,"start":0x300,"size_bytes":64,"line_bytes":8,"sets":2,
                "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]}}));
            board["connections"]
                .as_array_mut()
                .unwrap()
                .extend([edge(1, 2, 5, 0), edge(5, 0, 4, 0)]);
        }
        let result = run_board(&board, 1000);
        assert_eq!(result["stop_reason"], "fault", "{result}");
        assert_eq!(result["failure"], Value::Null);
        assert_eq!(result["fault"]["pc"], 0x104);
        assert_eq!(result["stats"]["committed"], 1);
        assert_eq!(result["layers"]["cpu/core"]["pipeline.store_retired"], 0);
    }
}

#[test]
fn instruction_sync_preserves_timing_and_counters_when_idle_suspension_changes() {
    let mut scan_events = None;
    for geometry in [None, Some((16, 1)), Some((256, 1)), Some((1024, 3))] {
        let mut board = self_modifying_board(true, true, true);
        if let Some((sets, ports)) = geometry {
            let l2 = &mut board["nodes"][6]["config"];
            l2["sets"] = json!(sets);
            l2["tag_ports"] = json!({"ports":ports,"issue_interval":2});
        }
        let mut awake = run_board(&board, 10000);
        board["nodes"][0]["pipeline_config"]["suspend_idle"] = json!(true);
        let config = Configuration::build(&board.to_string()).unwrap();
        let expected = config.run(10000).unwrap();
        let asleep: Value = serde_json::from_str(&expected).unwrap();
        assert_eq!(asleep["exit_code"], 42);
        assert_eq!(asleep["drain_complete"], true);
        let count = asleep["stats"]["events"].as_u64().unwrap();
        assert!(count < awake["stats"]["events"].as_u64().unwrap());
        awake["stats"]["events"] = json!(count);
        assert_eq!(awake, asleep);
        if geometry.is_some() {
            assert_eq!(*scan_events.get_or_insert(count), count);
        }
        if geometry.is_some_and(|(sets, _)| sets >= 256) {
            let mut sim = config.start(true, 10000).unwrap();
            let cutoff = Tick(401);
            let partial: Value =
                serde_json::from_str(&config.run_with_options(10000, cutoff.0, true).unwrap())
                    .unwrap();
            let counters = &partial["layers"]["cpu/core"];
            assert_eq!(counters["instruction_syncs"], 1);
            assert_eq!(counters["instruction_sync_completed"], 0);
            assert_eq!(counters["pipeline.edges"], 201);
            assert!(
                matches!(sim.advance(10000, cutoff).unwrap(), Outcome::Paused {tick,..} if tick == cutoff)
            );
            assert!(sim.checkpoint().is_err());
            assert!(
                matches!(sim.advance(10000, Tick(u64::MAX)).unwrap(), Outcome::Finished(report) if report == expected)
            );
        }
    }
}

#[test]
fn wrong_path_instruction_fence_never_starts_synchronization() {
    let mut board = cpu_board(&[0x00000463, 0x0000100f, 0x20000093, 0x0000b023]);
    board["nodes"][0]["five_stage"] = json!(true);
    board["nodes"][0]["pipeline_config"] = json!({"fetch_depth":4});
    let result = run_board(&board, 1000);
    assert_eq!(result["stop_reason"], "exit");
    assert_eq!(result["layers"]["cpu/core"]["instruction_syncs"], 0);
    assert_eq!(result["stats"]["committed"], 3);
}

fn buffered_load_board() -> Value {
    let mut board = cpu_board(&[
        0x30000093, 0x02a00193, 0x00308023, 0x00009203, 0x20000293, 0x0042b023,
    ]);
    board["nodes"][0]["five_stage"] = json!(true);
    board["nodes"][0]["pipeline_config"] = json!({"store_capacity":4,"fetch_depth":4});
    board["nodes"][2]["latency"] = json!(1);
    board["nodes"][1]["ranges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"start":0x300,"size_bytes":64}));
    let mut ram = fix_ram("data");
    ram["latency"] = json!(30);
    board["nodes"].as_array_mut().unwrap().push(ram);
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(1, 2, 4, 0));
    board
}

#[test]
fn ordinary_ram_remains_bufferable_through_cache_bypass_and_multiple_hops() {
    let mut board = buffered_load_board();
    board["nodes"][1]["capacity"] = json!(4);
    board["nodes"].as_array_mut().unwrap().extend([
        json!({"kind":"interconnect","name":"memory_bus","inputs":1,"capacity":1,
            "ranges":[{"start":0x300,"size_bytes":64}],"priority":[0]}),
        json!({"kind":"cache","name":"data_cache","config":{
            "read_only":false,"start":0x100,"size_bytes":64,"line_bytes":8,"sets":2,
            "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]}})
    ]);
    board["connections"][1] = edge(0, 1, 6, 0);
    board["connections"][4] = edge(1, 2, 5, 0);
    board["connections"]
        .as_array_mut()
        .unwrap()
        .extend([edge(6, 0, 1, 1), edge(5, 0, 4, 0)]);
    let result = run_board(&board, 10000);
    assert_eq!(result["stop_reason"], "exit");
    assert_eq!(result["exit_code"], 42);
    assert_eq!(result["layers"]["cpu/core"]["pipeline.store_retired"], 1);
    assert!(result["caches"]["data_cache"]["bypasses"].as_u64().unwrap() > 0);
}

fn shared_dma_board() -> Value {
    let mut board = cpu_board(&[
        0x30000293, 0x40000313, 0x02a00393, 0x00728023, 0x05500393, 0x00729823, 0x0ff0000f,
        0x00533023, 0x01128393, 0x00733423, 0x00100393, 0x00733823, 0x00733c23, 0x02033e03,
        0xffc38ee3, 0x0ff0000f, 0x0102de83, 0x0302cf03, 0x0102df83, 0x20000393, 0x0003b023,
    ]);
    let shared = json!({"start":0x300, "size_bytes":64});
    let nodes = board["nodes"].as_array_mut().unwrap();
    nodes[0]["stack_pointer"] = json!(0x200);
    nodes[1]["inputs"] = json!(3);
    nodes[1]["priority"] = json!([0, 1, 2]);
    nodes[1]["capacity"] = json!(3);
    nodes[1]["ranges"][0]["size_bytes"] = json!(256);
    nodes[1]["ranges"].as_array_mut().unwrap().extend([
        shared.clone(),
        json!({"start":0x400, "size_bytes":crate::devices::dma::Register::SPAN}),
    ]);
    nodes[2]["size_bytes"] = json!(256);
    nodes.extend([
        json!({"kind":"memory_mover","name":"dma","addr":0x400,"latency":2,"shared":shared,"window":4}),
        json!({"kind":"cache","name":"shared","config":{
            "read_only":false,"start":0x300,"size_bytes":64,"line_bytes":16,"sets":2,
            "lookup_latency":2,"install_latency":1,"response_latency":1,"bypass_latency":0,"observe":[0x300,0x310,0x311]}}),
        fix_ram("data"),
    ]);
    board["connections"].as_array_mut().unwrap().extend([
        edge(4, 0, 1, 2),
        edge(1, 2, 5, 0),
        edge(5, 0, 6, 0),
        edge(1, 3, 4, 0),
    ]);
    board
}

#[test]
fn dma_reads_dirty_source_and_preserves_neighbors_through_eviction() {
    for pipeline in [false, true] {
        let mut board = shared_dma_board();
        board["nodes"][0]["five_stage"] = json!(pipeline);
        let result = run_board(&board, 10000);
        assert_eq!(result["stop_reason"], "exit");
        assert_eq!(result["exit_code"], 0);
        let reads: Vec<_> = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tx| tx["kind"] == "read" && tx["addr"] == 0x310)
            .map(|tx| &tx["data"])
            .collect();
        assert_eq!(json!(reads), json!([[85, 42], [85, 42]]));
        assert_eq!(result["drain_complete"], true);
        assert_eq!(result["caches"]["shared"]["writebacks"], 1);
        assert_eq!(
            result["observations"]["shared"],
            json!([[0x300, 0, 42], [0x310, 85, 85], [0x311, 42, 42]])
        );
    }
}

#[test]
fn dma_rejects_separate_writable_caches_above_a_common_cache() {
    let mut board = shared_dma_board();
    board["nodes"][5]["config"]["observe"] = json!([]);
    for (port, name) in [(1, "private_data"), (2, "private_dma")] {
        let mut cache = board["nodes"][5].clone();
        cache["name"] = json!(name);
        let id = board["nodes"].as_array().unwrap().len() as u64;
        board["nodes"].as_array_mut().unwrap().push(cache);
        let index = if port == 1 { 1 } else { 4 };
        board["connections"][index]["target"]["node"] = json!(id);
        board["connections"][index]["target"]["port"] = json!(0);
        board["connections"]
            .as_array_mut()
            .unwrap()
            .push(edge(id, 0, 1, port));
    }
    let err = validate(&board.to_string()).unwrap_err();
    assert!(
        err.to_string().contains("outside the common data path"),
        "{err}"
    );
}

#[test]
fn dma_rejects_a_cache_line_smaller_than_its_largest_beat() {
    let mut board = shared_dma_board();
    board["nodes"][5]["config"]["line_bytes"] = json!(4);
    let err = validate(&board.to_string()).unwrap_err();
    assert!(err.to_string().contains("DMA transfer width"), "{err}");
}

#[test]
fn dma_rejects_traffic_bypassing_dirty_shared_lines() {
    let mut board = shared_dma_board();
    board["nodes"].as_array_mut().unwrap().extend([
        traffic("bypass", vec![read(100, 0x300)]),
        json!({"kind":"interconnect","name":"downstream","inputs":2,"priority":[0,1],"capacity":2,
        "ranges":[{"start":0x300,"size_bytes":64}]}),
    ]);
    board["connections"][6] = edge(5, 0, 8, 0);
    board["connections"]
        .as_array_mut()
        .unwrap()
        .extend([edge(7, 0, 8, 1), edge(8, 0, 6, 0)]);
    let err = validate(&board.to_string()).unwrap_err();
    assert!(
        err.to_string().contains("outside the common data path"),
        "{err}"
    );
}

#[test]
fn dma_rejects_private_instruction_cache_over_shared_data() {
    let mut board = shared_dma_board();
    let mut cache = board["nodes"][5].clone();
    cache["name"] = json!("private_instruction");
    cache["config"]["read_only"] = json!(true);
    cache["config"]["observe"] = json!([]);
    board["nodes"].as_array_mut().unwrap().push(cache);
    board["connections"][0] = edge(0, 0, 7, 0);
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(7, 0, 1, 0));
    let err = validate(&board.to_string()).unwrap_err();
    assert!(
        err.to_string().contains("outside the common data path")
            && err.to_string().contains(".ifetch"),
        "{err}"
    );
}

#[test]
fn functional_memory_respects_writable_routes_and_disjoint_read_only_windows() {
    for bypass in [false, true] {
        let mut board = cache_traffic(vec![read(0, 0)], json!({"size_bytes":64}));
        let nodes = board["nodes"].as_array_mut().unwrap();
        let mut other = nodes[1].clone();
        other["name"] = json!("readonly");
        other["config"]["start"] = json!(128);
        other["config"]["read_only"] = json!(true);
        nodes.extend([
            json!({"kind":"interconnect","name":"bus","inputs":1,"priority":[0],"capacity":2,"ranges":[{"start":0,"size_bytes":128},{"start":128,"size_bytes":64}]}),
            other,fix_ram("second")
        ]);
        board["connections"] = json!([
            edge(0, 0, 1, 0),
            edge(1, 0, 3, 0),
            edge(3, 0, 2, 0),
            edge(3, 1, 4, 0),
            edge(4, 0, 5, 0)
        ]);
        if bypass {
            board["nodes"][3]["inputs"] = json!(2);
            board["nodes"][3]["priority"] = json!([0, 1]);
            board["nodes"]
                .as_array_mut()
                .unwrap()
                .push(traffic("bypass", vec![write(1, 0, 9)]));
            board["connections"]
                .as_array_mut()
                .unwrap()
                .push(edge(6, 0, 3, 1));
        }
        let plan = super::super::Graph::parse(&board.to_string())
            .unwrap()
            .plan()
            .unwrap();
        let mut system = crate::memory::System::new(plan.port_order)
            .unwrap()
            .with_network(plan.network);
        for (id, (name, config)) in plan.caches {
            system.add_cache(id, name, config, 1).unwrap();
        }
        assert_eq!(system.guest_memory().is_ok(), !bypass);
    }
}

#[test]
fn blocking_instruction_limit_stops_at_retirement_before_the_next_fetch() {
    for (word, reason) in [
        (0x13, "instruction_limit"),
        (0x0001_3183, "instruction_limit"),
        (0x100f, "instruction_limit"),
        (
            crate::m5::Operation::Rpns.instruction(),
            "instruction_limit",
        ),
        (crate::m5::Operation::Exit.instruction(), "exit"),
        (0x2030_3023, "exit"),
    ] {
        let mut board = cpu_board(&[word, 0x13]);
        board["nodes"][0]["stack_pointer"] = json!(0x130);
        board["nodes"][0]["experiment"] = json!({"tick_femtoseconds":1000,"instruction_budget":1});
        let result = run_board(&board, 1000);
        assert_eq!(result["stop_reason"], reason, "{word:#x} {result}");
        assert_eq!(result["stats"]["committed"], 1);
        assert_eq!(
            result["measurement_end"], result["commits"][0]["at"],
            "{word:#x}"
        );
        assert_eq!(result["final_tick"], result["measurement_end"]);
        assert_eq!(
            result["transactions"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|tx| tx["kind"] == "fetch")
                .count(),
            1
        );
    }
}

#[test]
fn draining_a_late_exit_response_preserves_the_instruction_limit() {
    let mut board = cpu_board(&[0x13]);
    board["nodes"][0]["experiment"] = json!({"tick_femtoseconds":1000,"instruction_budget":1});
    board["nodes"][1]["response_latency"] = json!(4);
    add_external_exit(&mut board, 14);
    let result = run_board(&board, 1000);
    assert_eq!(result["measurement_end"], 16);
    assert_eq!(result["final_tick"], 19);
    assert_eq!(result["drain_complete"], true);
    assert_eq!(result["stop_reason"], "instruction_limit");
    assert_eq!(result["exit_code"], Value::Null);
}

fn minimal_ooo(overrides: Value) -> Value {
    let mut config = json!(crate::cpu::OutOfOrderConfig::minimal());
    config
        .as_object_mut()
        .unwrap()
        .extend(overrides.as_object().unwrap().clone());
    config
}

fn ooo_ram_board(words: &[u32]) -> Value {
    let mut board = cpu_board(words);
    board["nodes"][0]["out_of_order"] = json!({});
    board["nodes"][2]["latency"] = json!(1);
    board["nodes"][1]["ranges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"start":0x300,"size_bytes":64}));
    board["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"fixed_ram","name":"data","size_bytes":64,"latency":60,"capacity":2}));
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(1, 2, 4, 0));
    board
}

#[test]
fn out_of_order_replays_a_younger_read_invalidated_by_external_traffic() {
    for (cached, address, result, replays) in [
        (false, 0x138, 7, 1),
        (false, 0x13c, 0, 0),
        (true, 0x13c, 0, 1),
        (true, 0x137, 0, 0),
    ] {
        let mut board = ooo_ram_board(&[
            0x30002283, 0x13828293, 0x0002a303, 0x13802383, 0x20000193, 0x0071b023,
        ]);
        board["nodes"][1]["inputs"] = json!(3);
        board["nodes"][1]["priority"] = json!([0, 1, 2]);
        board["nodes"]
            .as_array_mut()
            .unwrap()
            .push(traffic("writer", vec![write(40, address, 7)]));
        board["connections"]
            .as_array_mut()
            .unwrap()
            .push(edge(5, 0, 1, 2));
        if cached {
            board["nodes"].as_array_mut().unwrap().push(json!({"kind":"cache","name":"shared","config":{
                "read_only":false,"start":0x100,"size_bytes":64,"line_bytes":8,"sets":8,"mshrs":4,"demand_slots":4,
                "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]}}));
            board["connections"][2] = edge(1, 0, 6, 0);
            board["connections"]
                .as_array_mut()
                .unwrap()
                .push(edge(6, 0, 2, 0));
        }
        let report = run_board(&board, 5000);
        assert_eq!(report["exit_code"], result);
        assert_eq!(
            report["layers"]["cpu/core"]["ooo.memory_order_violations"],
            replays
        );
        assert_eq!(report["drain_complete"], true);
    }
}

#[test]
fn out_of_order_timing_microbenchmarks() {
    let run = |body: &[u32], iq: usize| {
        let mut words = body.to_vec();
        words.extend([0x20000193, 0x0041b023]);
        let mut board = ooo_ram_board(&words);
        board["nodes"][0]["out_of_order"] = json!({"issue_queue_entries": iq});
        let result = run_board(&board, 5000);
        assert_eq!(result["drain_complete"], true);
        let stats = &result["layers"]["cpu/core"];
        [
            &result["exit_code"],
            &stats["ooo.committed"],
            &stats["ooo.cycles"],
            &stats["ooo.branch_redirects"],
            &stats["ooo.issue_queue_full_cycles"],
        ]
        .map(|v| v.as_u64().unwrap())
    };
    let independent = [0x00100213, 0x00200213, 0x00300213, 0x00400213];
    let chain = [0x00100213, 0x00120213, 0x00120213, 0x00120213];
    let load = [0x30002283, 0x00128213, 0x00120213, 0x00120213];
    let hidden = [0x30002283, 0x00100213, 0x00120213, 0x00120213];
    let taken = [0x00000463, 0x00900213, 0x00120213];
    let straight = [0x00001463, 0x00000213, 0x00120213];
    assert_eq!(run(&independent, 64), [4, 6, 15, 0, 0]);
    assert_eq!(run(&chain, 64), [4, 6, 18, 0, 0]);
    assert_eq!(run(&hidden, 64), [3, 6, 45, 0, 0]);
    assert_eq!(run(&load, 64), [3, 6, 48, 0, 0]);
    assert_eq!(run(&straight, 64), [1, 5, 16, 0, 0]);
    assert_eq!(run(&taken, 64), [1, 4, 24, 1, 0]);
    assert_eq!(run(&hidden, 1), [3, 6, 59, 0, 56]);
}

#[test]
fn out_of_order_fetch_walk_counts_only_blocked_edges() {
    for latency in [1, 9] {
        let mut board = ooo_ram_board(&[
            0xfff00193, 0x3b019073, 0x01f00193, 0x3a019073, 0x00100193, 0x03f19193, 0x00118193,
            0x18019073, 0x13000193, 0x30519073, 0x30001073, 0x30200073, 0x20000193, 0x02a00213,
            0x0041b023,
        ]);
        board["nodes"][0]["machine_mode"] = json!(true);
        board["nodes"][0]["sv39"] = json!({});
        board["nodes"][0]["out_of_order"] = json!(crate::cpu::OutOfOrderConfig::minimal());
        board["nodes"][0]["cycle"] = json!(1);
        board["nodes"][0]["stack_pointer"] = json!(0x180);
        board["nodes"][1]["ranges"][0]["size_bytes"] = json!(128);
        board["nodes"][2]["size_bytes"] = json!(128);
        board["nodes"][1]["ranges"][2]["start"] = json!(0x1000);
        board["nodes"][4]["latency"] = json!(latency);
        let result = run_board(&board, 5000);
        assert_eq!(result["exit_code"], 42);
        let walk = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["addr"] == 0x1000)
            .expect("Sv39 root PTE read");
        assert_eq!(
            walk["delivered_at"].as_u64().unwrap() - walk["accepted_at"].as_u64().unwrap(),
            latency
        );
        assert_eq!(
            result["layers"]["cpu/core"]["ooo.fetch_walk_wait_cycles"],
            latency - 1
        );
        if latency == 9 {
            let at = walk["accepted_at"].as_u64().unwrap() + 4;
            let resumed = drain_and_resume(&board, at, |stats| {
                assert_eq!(stats["ooo.fetch_walk_wait_cycles"], 4);
            });
            assert_eq!(resumed["exit_code"], 42);
        }
    }
}

#[test]
fn out_of_order_rejects_request_window_overflow_before_graph_sizing() {
    let mut board = cpu_board(&[0x13]);
    board["nodes"][0]["out_of_order"] = json!({"rob_entries":usize::MAX - 1});
    board["nodes"][1]["capacity"] = json!(1);
    let error = validate(&board.to_string()).unwrap_err();
    assert!(
        error.to_string().contains("CPU request window overflow"),
        "{error}"
    );
}

#[test]
fn out_of_order_cancelled_loads_keep_their_request_slots_until_delivery() {
    for latency in [1, 300] {
        let mut board = ooo_ram_board(&[
            0x30000093, 0x00900293, 0x020001b3, 0x00018463, 0x0000b203, 0xfff28293, 0xfe0298e3,
            0x0080b203, 0x20000313, 0x00433023,
        ]);
        board["nodes"][0]["out_of_order"] = json!({"rob_entries":3,"multiply_latency":6});
        board["nodes"][4]["latency"] = json!(latency);
        board["nodes"][4]["capacity"] = json!(16);
        let result = run_board(&board, 10000);
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["drain_complete"], true);
        let stats = &result["layers"]["cpu/core"];
        let cancelled = stats["ooo.loads_cancelled"].as_u64().unwrap();
        assert_eq!(
            stats["ooo.loads_sent"].as_u64().unwrap(),
            stats["ooo.loads_completed"].as_u64().unwrap() + cancelled
        );
        let commits = result["commits"].as_array().unwrap();
        assert!(commits.iter().all(|c| c["pc"] != 0x110));
        assert_eq!(commits.iter().filter(|c| c["pc"] == 0x11c).count(), 1);
        if latency == 300 {
            assert!(cancelled > 0);
            let reads: Vec<_> = result["transactions"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|t| t["kind"] == "read")
                .collect();
            assert!(reads.iter().any(|t| t["addr"] == 0x308));
            let peak = reads
                .iter()
                .map(|r| {
                    let at = r["arrived_at"].as_u64().unwrap();
                    reads
                        .iter()
                        .filter(|t| {
                            t["arrived_at"].as_u64().unwrap() <= at
                                && t["delivered_at"].as_u64().unwrap() > at
                        })
                        .count()
                })
                .max()
                .unwrap();
            assert!(peak <= 5 && peak > 1);
        }
    }
}

#[test]
fn out_of_order_replays_only_executed_dependencies_after_late_store_address() {
    for (capacity, late, intervening, expected, violations, cancelled) in [
        (1, 0x0074a023, 0x00000013, 7, 1, 1),
        (2, 0x0074a023, 0x00000013, 7, 1, 0),
        (2, 0x0074a223, 0x00000013, 0, 1, 0),
        (2, 0x0074a823, 0x00000013, 0, 0, 0),
        (2, 0x0074a023, 0x00032023, 0, 1, 0),
        (2, 0x0074a023, 0x00031023, 0, 0, 0),
    ] {
        let mut board = ooo_ram_board(&[
            0x30000313,
            0x02032283,
            0x00700393,
            0x005304b3,
            late,
            intervening,
            0x00032403,
            0x20000513,
            0x00853023,
        ]);
        board["nodes"][4]["capacity"] = json!(capacity);
        let result = run_board(&board, 5000);
        assert_eq!(result["exit_code"], expected);
        assert_eq!(result["drain_complete"], true);
        let stats = &result["layers"]["cpu/core"];
        assert_eq!(stats["ooo.memory_order_violations"], violations);
        assert_eq!(stats["ooo.loads_cancelled"], cancelled);
        assert_eq!(
            stats["ooo.loads_sent"].as_u64().unwrap(),
            stats["ooo.loads_completed"].as_u64().unwrap() + cancelled
        );
        let pcs: Vec<_> = result["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["pc"].as_u64().unwrap())
            .collect();
        assert_eq!(pcs, (0x100..0x124).step_by(4).collect::<Vec<_>>());
    }
}

#[test]
fn out_of_order_partial_overlap_holds_only_aliasing_loads() {
    for (word, addr) in [(0x0080b203, 0x308), (0x0040a203, 0x304)] {
        let board = ooo_ram_board(&[
            0x30000093, 0x0020a023, 0x0000b183, word, 0x20000293, 0x0002b023,
        ]);
        let result = run_board(&board, 5000);
        assert_eq!(result["exit_code"], 0);
        let tx = result["transactions"].as_array().unwrap();
        let ack = tx
            .iter()
            .find(|t| t["kind"] == "write" && t["addr"] == 0x300)
            .unwrap()["delivered_at"]
            .as_u64()
            .unwrap();
        let arrival = |address: u64| {
            tx.iter()
                .find(|t| t["kind"] == "read" && t["addr"] == address)
                .unwrap()["arrived_at"]
                .as_u64()
                .unwrap()
        };
        assert!(arrival(0x300) >= ack);
        assert_eq!(arrival(addr) < ack, addr == 0x308);
        let cpu = &result["layers"]["cpu/core"];
        assert_eq!(cpu["ooo.loads_sent"], 2);
        assert_eq!(cpu["ooo.loads_completed"], 2);
        assert_eq!(cpu["ooo.memory_order_violations"], 0);
    }
}

#[test]
fn out_of_order_cache_miss_retry_preserves_one_load_per_instruction() {
    for mshrs in [1, 2] {
        let mut board =
            ooo_ram_board(&[0x30000093, 0x0000b183, 0x0080b203, 0x20000293, 0x0042b023]);
        board["nodes"][0]["out_of_order"] = json!({"load_queue_entries":2,"cache_load_ports":2});
        board["nodes"].as_array_mut().unwrap().push(json!({"kind":"cache","name":"data_cache","config":{
            "read_only":false,"start":0x300,"size_bytes":64,"line_bytes":8,"sets":2,"mshrs":mshrs,"demand_slots":2,
            "lookup_latency":1,"response_latency":0,"bypass_latency":0,"install_latency":0,"observe":[]}}));
        board["connections"][1] = edge(0, 1, 5, 0);
        board["connections"]
            .as_array_mut()
            .unwrap()
            .push(edge(5, 0, 1, 1));
        let result = run_board(&board, 5000);
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["outstanding"], 0);
        assert_eq!(result["stats"]["committed"], 5);
        let cache = &result["caches"]["data_cache"];
        assert_eq!(cache["mshr_full"], u64::from(mshrs == 1));
        assert_eq!(cache["fill_bytes"], 16);
        let stats = &result["layers"]["cpu/core"];
        assert_eq!(stats["ooo.loads_sent"], 2);
        assert_eq!(stats["ooo.loads_completed"], 2);
        assert_eq!(stats["ooo.loads_cancelled"], 0);
    }
}

#[test]
fn out_of_order_load_retries_preserve_single_completion_and_retirement_order() {
    for reverse in [true, false] {
        let second = if reverse { 0x0400b203 } else { 0x0080b203 };
        let mut board = ooo_ram_board(&[0x30000093, 0x0000b183, second, 0x20000293, 0x0042b023]);
        board["nodes"][0]["out_of_order"] = json!({"load_queue_entries":2});
        board["nodes"][4]["capacity"] = json!(1);
        if reverse {
            board["nodes"][1]["ranges"]
                .as_array_mut()
                .unwrap()
                .push(json!({"start":0x340,"size_bytes":64}));
            board["nodes"].as_array_mut().unwrap().push(fix_ram("fast"));
            board["connections"]
                .as_array_mut()
                .unwrap()
                .push(edge(1, 3, 5, 0));
        }
        let result = run_board(&board, 5000);
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["drain_complete"], true);
        let mut reads: Vec<_> = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["kind"] == "read")
            .collect();
        assert_eq!(reads.len(), 2);
        reads.sort_by_key(|t| t["addr"].as_u64().unwrap());
        assert_eq!(reads[0]["addr"], 0x300);
        let first = reads[0]["delivered_at"].as_u64().unwrap();
        let second = reads[1]["delivered_at"].as_u64().unwrap();
        assert!(reads[1]["arrived_at"].as_u64().unwrap() < first);
        assert_eq!(second < first, reverse);
        assert_eq!(
            reads[1]["retries"].as_array().unwrap().len(),
            usize::from(!reverse)
        );
        let stats = &result["layers"]["cpu/core"];
        assert_eq!(stats["ooo.loads_sent"], 2);
        assert_eq!(stats["ooo.loads_completed"], 2);
        assert_eq!(stats["ooo.loads_cancelled"], 0);
        assert_eq!(
            result["commits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["pc"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [0x100, 0x104, 0x108, 0x10c, 0x110]
        );
    }
}

#[test]
fn out_of_order_store_capacity_limits_retirement_until_real_ram_ack() {
    let mut board = ooo_ram_board(&[0x30000093, 0x0020b023, 0x0020b423, 0]);
    board["nodes"][0]["out_of_order"] = json!({"store_queue_entries": 1});
    let result = run_board(&board, 5000);
    let stats = &result["layers"]["cpu/core"];
    let first = result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tx| tx["kind"] == "write")
        .unwrap();
    assert!(
        result["commits"][2]["at"].as_u64().unwrap() >= first["delivered_at"].as_u64().unwrap()
    );
    assert_eq!(stats["ooo.stores_committed"], 2);
    assert_eq!(stats["ooo.store_writes_completed"], 1);
    assert!(stats["ooo.store_queue_full_cycles"].as_u64().unwrap() > 0);
    assert_eq!(result["outstanding"], 0);
}

#[test]
fn out_of_order_store_writeback_waits_for_commit_feedback() {
    for (cycle, config, gap) in [
        (1, json!({}), 2),
        (3, json!({}), 6),
        (3, minimal_ooo(json!({})), 0),
        (3, json!({"commit_to_iew_delay": 0}), 0),
        (3, json!({"commit_to_iew_delay": 3}), 12),
    ] {
        let mut board = ooo_ram_board(&[0x30000093, 0x0020b023, 0x0020b423, 0x0330000f, 0]);
        board["nodes"][0]["cycle"] = json!(cycle);
        board["nodes"][0]["out_of_order"] = config;
        let result = run_board(&board, 5000);
        let writes: Vec<_> = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tx| tx["kind"] == "write")
            .collect();
        assert_eq!(writes.len(), 2);
        for (index, tx) in writes.iter().enumerate() {
            let retired = result["commits"][index + 1]["at"].as_u64().unwrap();
            assert_eq!(tx["addr"], 0x300 + 8 * index);
            assert_eq!(tx["arrived_at"], retired + gap);
        }
        assert_eq!(
            result["layers"]["cpu/core"]["ooo.store_writes_completed"],
            2
        );
        assert_eq!(result["outstanding"], 0);
    }
}

#[test]
fn out_of_order_store_writeback_obeys_ports_and_overlap() {
    for (ports, second) in [(1, 0x0020b423), (2, 0x0020b423), (2, 0x0020a223)] {
        let mut board = ooo_ram_board(&[0x30000093, 0x0020b023, second, 0x0330000f, 0]);
        board["nodes"][0]["out_of_order"] = json!({"cache_store_ports":ports});
        let result = run_board(&board, 5000);
        let writes: Vec<_> = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["kind"] == "write")
            .collect();
        assert_eq!(writes.len(), 2);
        let first = writes[0]["arrived_at"].as_u64().unwrap();
        let next = writes[1]["arrived_at"].as_u64().unwrap();
        let ack = writes[0]["delivered_at"].as_u64().unwrap();
        if second == 0x0020a223 {
            assert!(next >= ack);
        } else {
            assert!(next < ack);
            assert_eq!(next == first, ports == 2);
        }
        assert_eq!(
            result["layers"]["cpu/core"]["ooo.store_writes_completed"],
            2
        );
    }
}

#[test]
fn out_of_order_reversed_store_responses_release_only_a_completed_prefix() {
    let mut board = ooo_ram_board(&[
        0x30000093, 0x0020b023, 0x0420b023, 0x0020b423, 0x0330000f, 0,
    ]);
    board["nodes"][0]["out_of_order"] = json!({"store_queue_entries":2});
    board["nodes"][1]["ranges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"start":0x340,"size_bytes":64}));
    board["nodes"].as_array_mut().unwrap().push(fix_ram("fast"));
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(1, 3, 5, 0));
    let result = run_board(&board, 5000);
    let writes: Vec<_> = result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "write")
        .collect();
    assert_eq!(writes.len(), 3);
    let first = writes.iter().find(|t| t["addr"] == 0x300).unwrap()["delivered_at"]
        .as_u64()
        .unwrap();
    let fast = writes.iter().find(|t| t["addr"] == 0x340).unwrap()["delivered_at"]
        .as_u64()
        .unwrap();
    assert!(fast < first);
    assert!(result["commits"][3]["at"].as_u64().unwrap() >= first);
    assert_eq!(
        result["layers"]["cpu/core"]["ooo.store_writes_completed"],
        3
    );
    assert_eq!(result["outstanding"], 0);
}

#[test]
fn out_of_order_stop_respects_pending_store_feedback() {
    let mut board = ooo_ram_board(&[0x30000093, 0x0020b023, 0x0020b423, 0]);
    board["nodes"][0]["cycle"] = json!(3);
    board["nodes"][0]["out_of_order"] = json!({"trap_latency": 0});
    let result = run_board(&board, 5000);
    let end = result["measurement_end"].as_u64().unwrap();
    assert_eq!(result["layers"]["cpu/core"]["ooo.stores_committed"], 2);
    assert_eq!(result["layers"]["cpu/core"]["ooo.store_writes_sent"], 0);
    assert_eq!(result["outstanding"], 0);
    assert_eq!(result["drain_complete"], true);
    let writes: Vec<_> = result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tx| tx["kind"] == "write")
        .collect();
    assert_eq!(writes.len(), 2);
    for (index, tx) in writes.iter().enumerate() {
        let earliest = result["commits"][index + 1]["at"].as_u64().unwrap() + 6;
        assert!(end < earliest);
        assert_eq!(tx["addr"], 0x300 + 8 * index);
        assert!(tx["arrived_at"].as_u64().unwrap() >= earliest);
        assert!(tx["delivered_at"].as_u64().unwrap() > end);
    }
}

#[test]
fn out_of_order_stop_drains_both_retired_stores() {
    let mut board = ooo_ram_board(&[0x30000093, 0x0020b023, 0x0020b423, 0]);
    board["nodes"][4]["capacity"] = json!(1);
    let result = run_board(&board, 5000);
    let stats = &result["layers"]["cpu/core"];
    assert_eq!(stats["ooo.stores_committed"], 2);
    assert_eq!(stats["ooo.store_writes_completed"], 0);
    assert_eq!(result["drain_complete"], true);
    assert_eq!(result["outstanding"], 0);
    let writes = result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "write")
        .collect::<Vec<_>>();
    assert_eq!(writes.len(), 2);
    assert!(
        writes
            .iter()
            .any(|tx| !tx["retries"].as_array().unwrap().is_empty())
    );
    assert!(
        writes
            .iter()
            .all(|t| t["delivered_at"].as_u64().unwrap()
                > result["measurement_end"].as_u64().unwrap())
    );
}

#[test]
fn out_of_order_real_ram_waits_for_the_youngest_partial_store() {
    for (store, expected) in [(0x0060a023, 7), (0x006080a3, 1834), (0x0060a223, 42)] {
        let mut board = ooo_ram_board(&[
            0x30000093, 0x02a00193, 0x0030a023, 0x00700313, store, 0x0000a203, 0x20000293,
            0x0042b023,
        ]);
        board["nodes"][0]["out_of_order"] = json!({"store_queue_entries":2});
        let result = run_board(&board, 5000);
        assert_eq!(result["exit_code"], expected);
        assert_eq!(result["drain_complete"], true);
        let tx = result["transactions"].as_array().unwrap();
        let exit = tx.iter().find(|t| t["addr"] == 0x200).unwrap();
        let writes = tx
            .iter()
            .filter(|t| t["kind"] == "write" && t["addr"] != 0x200)
            .collect::<Vec<_>>();
        assert_eq!(writes.len(), 2);
        assert!(
            writes.iter().all(
                |t| t["delivered_at"].as_u64().unwrap() <= exit["arrived_at"].as_u64().unwrap()
            )
        );
        let stats = &result["layers"]["cpu/core"];
        assert_eq!(stats["ooo.store_writes_completed"], 2);
        assert_eq!(stats["ooo.load_forwarded"], u64::from(expected != 1834));
        assert_eq!(stats["ooo.loads_sent"], u64::from(expected == 1834));
        assert_eq!(
            stats["ooo.store_buffer_wait_events"].as_u64().unwrap() > 0,
            expected == 1834
        );
    }
}

#[test]
fn out_of_order_fence_orders_independent_ram_accesses() {
    for machine in [false, true] {
        for fenced in [false, true] {
            let middle = if fenced { 0x0330000f } else { 0x13 };
            let mut board = ooo_ram_board(&[
                0x30000093, 0x0020b023, middle, 0x0080b183, 0x20000213, 0x00323023,
            ]);
            board["nodes"][0]["machine_mode"] = json!(machine);
            let result = run_board(&board, 5000);
            assert_eq!(result["exit_code"], 0, "{result}");
            assert_eq!(result["drain_complete"], true);
            let tx = result["transactions"].as_array().unwrap();
            let write = tx.iter().find(|t| t["addr"] == 0x300).unwrap();
            let read = tx.iter().find(|t| t["addr"] == 0x308).unwrap();
            let accepted = write["accepted_at"].as_u64().unwrap();
            let complete = write["completed_at"].as_u64().unwrap();
            let ack = write["delivered_at"].as_u64().unwrap();
            let retired = result["commits"][2]["at"].as_u64().unwrap();
            let sent = read["arrived_at"].as_u64().unwrap();
            assert!(accepted < complete && complete <= ack);
            if fenced {
                assert!(retired <= sent);
            }
            assert_eq!(
                ack <= retired,
                fenced,
                "machine={machine} ack={ack} retired={retired}"
            );
            assert_eq!(
                ack <= sent,
                fenced,
                "machine={machine} ack={ack} sent={sent}"
            );
            assert_eq!(result["layers"]["cpu/core"]["instruction_syncs"], 0);
        }
    }
}

#[test]
fn out_of_order_fence_i_replaces_a_trained_jump() {
    for cached in [false, true] {
        for modified in [false, true] {
            let store = if modified { 0x10702023 } else { 0x13 };
            let words = [
                0x00c0006f, 0x02a00513, 0x01c0006f, 0x00051c63, 0x00100513, 0x01300393, store,
                0x0000100f, 0xfe1ff06f, 0x20000093, 0x00a0b023,
            ];
            let mut board = if cached {
                split_l1_board(&words, false)
            } else {
                cpu_board(&words)
            };
            let reference = run_board(&board, 10000);
            assert_eq!(reference["exit_code"], if modified { 42 } else { 1 });
            for entries in [0, 16] {
                board["nodes"][0]["out_of_order"] = json!({"btb_entries":entries});
                let result = run_board(&board, 10000);
                assert_eq!(result["drain_complete"], true);
                assert_eq!(
                    result["layers"]["cpu/core"]["instruction_sync_completed"],
                    1
                );
                let trace = |r: &Value| {
                    r["commits"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| {
                            (
                                c["pc"].as_u64().unwrap(),
                                c["instruction"].as_u64().unwrap(),
                            )
                        })
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    trace(&result),
                    trace(&reference),
                    "cached={cached} modified={modified} btb={entries}"
                );
                assert_eq!(result["exit_code"], reference["exit_code"]);
            }
        }
    }
}

#[test]
fn out_of_order_load_request_waits_for_execute() {
    for cycle in [1u64, 3] {
        for (config, edges) in [
            (minimal_ooo(json!({})), 0),
            (minimal_ooo(json!({"issue_to_execute_delay":3})), 3),
            (json!({"issue_to_execute_delay":0}), 4),
            (json!({}), 5),
        ] {
            let mut board = ooo_ram_board(&[0x30003083, 0]);
            board["nodes"][0]["cycle"] = json!(cycle);
            board["nodes"][0]["out_of_order"] = config;
            let result = run_board(&board, 5000);
            let tx = result["transactions"].as_array().unwrap();
            let fetch = tx[0]["delivered_at"].as_u64().unwrap();
            let mut reads = tx
                .iter()
                .filter(|t| t["kind"] == "read" && t["addr"] == 0x300);
            let read = reads.next().unwrap();
            assert_eq!(read["arrived_at"], (fetch.div_ceil(cycle) + edges) * cycle);
            assert!(reads.next().is_none());
            assert_eq!(result["commits"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn out_of_order_retirement_waits_for_commit_ready_edge() {
    for cycle in [1u64, 3] {
        for (delay, extra) in [(0, 0), (1, 2), (3, 4)] {
            let mut board = ooo_ram_board(&[0x00100093, 0]);
            board["nodes"][0]["cycle"] = json!(cycle);
            board["nodes"][0]["out_of_order"] = minimal_ooo(json!({"iew_to_commit_delay":delay}));
            let result = run_board(&board, 5000);
            let fetch = result["transactions"][0]["delivered_at"].as_u64().unwrap();
            assert_eq!(
                result["commits"][0]["at"],
                (fetch.div_ceil(cycle) + 1 + extra) * cycle
            );
        }
    }
}

#[test]
fn out_of_order_rejects_unrepresentable_stage_delays() {
    let mut board = cpu_board(&[0x13]);
    for field in [
        "fetch_to_decode_delay",
        "decode_to_rename_delay",
        "rename_to_iew_delay",
        "rename_to_rob_delay",
        "iew_to_rename_delay",
        "commit_to_rename_delay",
        "commit_to_iew_delay",
        "issue_to_execute_delay",
        "iew_to_commit_delay",
        "iew_to_fetch_delay",
        "commit_to_fetch_delay",
        "decode_to_fetch_delay",
        "rename_to_decode_delay",
        "commit_to_decode_delay",
        "trap_latency",
        "fetch_trap_latency",
    ] {
        board["nodes"][0]["out_of_order"] = json!({(field): u64::MAX/2});
        validate(&board.to_string()).unwrap();
        board["nodes"][0]["out_of_order"][field] = json!(u64::MAX / 2 + 1);
        assert!(
            validate(&board.to_string())
                .unwrap_err()
                .to_string()
                .contains(field),
            "{field}"
        );
    }
}

#[test]
fn out_of_order_device_write_retires_only_on_a_successful_response() {
    for (store, success) in [(0x0041b023, true), (0x0041a023, false)] {
        let mut board = ooo_ram_board(&[0x20000193, 0x02a00213, store, 0x00100293]);
        board["nodes"][1]["response_latency"] = json!(9);
        let report = run_board(&board, 5000);
        let writes: Vec<_> = report["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tx| tx["addr"] == 0x200)
            .collect();
        assert_eq!(writes.len(), 1);
        let delivered = writes[0]["delivered_at"].as_u64().unwrap();
        let commits = report["commits"].as_array().unwrap();
        if success {
            assert_eq!(report["exit_code"], 42);
            assert_eq!(commits.len(), 3);
            assert_eq!(commits[2]["pc"], 0x108);
            assert!(commits[2]["at"].as_u64().unwrap() >= delivered);
        } else {
            assert_eq!(report["stop_reason"], "fault");
            assert!(report["exit_code"].is_null());
            assert_eq!(report["fault"]["pc"], 0x108);
            assert_eq!(report["fault"]["addr"], 0x200);
            assert_eq!(commits.len(), 2);
        }
        assert_eq!(report["drain_complete"], true);
    }
}

#[test]
fn wrong_path_load_obeys_first_hop_and_iew_timing() {
    for execution in [0, 1, 3] {
        for feedback in [0, 1, 3] {
            for width in [1, 4] {
                let mut board = ooo_ram_board(&[0x00000463, 0x30002283, 0x20000193, 0x0051b023]);
                board["nodes"][0]["out_of_order"] = minimal_ooo(json!({
                    "fetch_width":4,"fetch_depth":4,"decode_width":4,"rename_width":4,"dispatch_width":4,"issue_width":width,
                    "issue_to_execute_delay":execution,"iew_to_commit_delay":1,"commit_to_iew_delay":feedback
                }));
                let invalid = 4 + 2 * execution;
                let issued = if width == 1 { invalid } else { invalid - 2 };
                let accepted = run_board(&board, 5000);
                let load = accepted["transactions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|tx| tx["addr"] == 0x300)
                    .unwrap();
                assert_eq!(load["attempts"], json!([issued]));
                assert_eq!(load["accepted_at"], issued);
                assert_eq!(load["delivered_at"], issued + 60);
                assert!(load["withdrawn_at"].is_null());
                assert_eq!(accepted["exit_code"], 0);
                assert_eq!(accepted["drain_complete"], true);
                let stats = &accepted["layers"]["cpu/core"];
                assert_eq!(stats["ooo.loads_sent"], 1);
                assert_eq!(stats["ooo.loads_cancelled"], 1);
                assert_eq!(stats["ooo.loads_completed"], 0);
                assert_eq!(stats["ooo.committed"], 3);
                let data = &accepted["transport_totals"]["port/core.1"];
                assert_eq!(data["invalidated"], 1);
                assert_eq!(data["late_responses"], 1);
                assert_eq!(data["accepted"], data["delivered"]);
                assert_eq!(data["inflight_end"], 0);
                board["nodes"][1]["inputs"] = json!(3);
                board["nodes"][1]["priority"] = json!([2, 0, 1]);
                board["nodes"][4]["capacity"] = json!(1);
                board["nodes"][4]["latency"] = json!(3);
                board["nodes"]
                    .as_array_mut()
                    .unwrap()
                    .push(traffic("contender", vec![read(issued, 0x308)]));
                board["connections"]
                    .as_array_mut()
                    .unwrap()
                    .push(edge(5, 0, 1, 2));
                let report = run_board(&board, 5000);
                let load = report["transactions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|tx| tx["addr"] == 0x300)
                    .unwrap();
                assert_eq!(load["attempts"], json!([issued]), "{load}");
                assert_eq!(
                    load["withdrawn_at"],
                    invalid + 2 * feedback,
                    "{load} execution {execution} feedback {feedback}"
                );
                assert_eq!(report["exit_code"], 0);
                assert_eq!(report["drain_complete"], true);
                assert_eq!(report["layers"]["cpu/core"]["ooo.committed"], 3);
            }
        }
    }
}

#[test]
fn out_of_order_withdraws_a_squashed_load_before_acceptance() {
    let mut board = ooo_ram_board(&[0x020000b3, 0x00008463, 0x30002283, 0x20000193, 0x0051b023]);
    board["nodes"][0]["out_of_order"] = minimal_ooo(json!({
        "fetch_width":4,"fetch_depth":4,"decode_width":4,"rename_width":4,"dispatch_width":4,"issue_width":4,"multiply_latency":3
    }));
    board["nodes"][1]["inputs"] = json!(3);
    board["nodes"][1]["priority"] = json!([2, 0, 1]);
    board["nodes"][1]["capacity"] = json!(1);
    board["nodes"]
        .as_array_mut()
        .unwrap()
        .push(traffic("contender", vec![read(1, 0x308)]));
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(5, 0, 1, 2));
    let report = run_board(&board, 5000);
    let load = report["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tx| tx["addr"] == 0x300)
        .unwrap();
    assert!(load["withdrawn_at"].is_number(), "{load}");
    assert!(load["accepted_at"].is_null());
    assert!(load["delivered_at"].is_null());
    assert_eq!(report["exit_code"], 0);
    assert_eq!(report["drain_complete"], true);
    let stats = &report["layers"]["cpu/core"];
    assert_eq!(stats["ooo.loads_sent"], 0);
    assert_eq!(stats["ooo.loads_cancelled"], 0);
    assert_eq!(stats["ooo.loads_completed"], 0);
}

#[test]
fn out_of_order_late_load_cannot_overwrite_reused_register() {
    for latency in [9, 10, 11] {
        let mut board = cpu_board(&[
            0x020000b3, 0x00008663, 0xff013283, 0x00900313, 0x02a00293, 0x20000093, 0x0050b023, 0,
        ]);
        board["nodes"][0]["cycle"] = json!(1);
        board["nodes"][0]["out_of_order"] = minimal_ooo(json!({
            "fetch_width":4,"fetch_depth":8,"decode_width":4,"rename_width":4,"dispatch_width":4,
            "issue_width":4,"wb_width":1,"physical_registers":35,"multiply_latency":10,"squash_width":1
        }));
        board["nodes"][2]["latency"] = json!(latency);
        board["nodes"][2]["capacity"] = json!(4);
        let result = run_board(&board, 5000);
        let tx = result["transactions"].as_array().unwrap();
        let load = tx
            .iter()
            .find(|t| t["addr"] == 0x130 && t["kind"] == "read")
            .unwrap();
        let issued = tx[0]["delivered_at"].as_u64().unwrap();
        assert_eq!(load["delivered_at"], issued + latency);
        assert_eq!(result["exit_code"], 42);
        assert_eq!(result["drain_complete"], true);
        let commits = result["commits"].as_array().unwrap();
        assert_eq!(
            commits
                .iter()
                .map(|c| c["pc"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [0x100, 0x104, 0x110, 0x114, 0x118]
        );
        let stats = &result["layers"]["cpu/core"];
        assert_eq!(stats["ooo.squashed"], stats["ooo.squash_cycles"]);
        assert!(stats["ooo.squashed"].as_u64().unwrap() >= 2);
        let drained = drain_and_resume(&board, issued + 10, |stats| {
            let released = stats["ooo.squashed"].as_u64().unwrap();
            assert!(released > 0 && released < stats["ooo.invalidated"].as_u64().unwrap());
        });
        assert_eq!(drained["exit_code"], 42);
        assert_eq!(
            drained["layers"]["cpu/core"]["ooo.squashed"],
            stats["ooo.squashed"]
        );
    }
}

fn drain_and_resume(board: &Value, pause: u64, check: impl FnOnce(&Value)) -> Value {
    let config = Configuration::build(&board.to_string()).unwrap();
    let mut sim = config.start(true, 1000).unwrap();
    let Outcome::Paused { events, tick } = sim.advance(5000, Tick(pause)).unwrap() else {
        panic!("expected a paused CPU");
    };
    assert_eq!(tick, Tick(pause));
    let prefix: Value =
        serde_json::from_str(&config.run_with_options(events, pause, true).unwrap()).unwrap();
    assert_eq!(prefix["measurement_end"], pause);
    check(&prefix["layers"]["cpu/core"]);
    assert!(sim.checkpoint().is_err());
    assert!(matches!(sim.drain(1).unwrap(), Outcome::Paused { .. }));
    assert!(matches!(sim.drain(5000).unwrap(), Outcome::Paused { .. }));
    let bytes = sim.checkpoint().unwrap();
    let mut changed = board.clone();
    changed["nodes"][0]["cycle"] = json!(3);
    let incompatible = Configuration::build(&changed.to_string()).unwrap();
    assert!(incompatible.restore(&bytes).is_err());
    let mut restored = config.restore(&bytes).unwrap();
    assert_eq!(restored.checkpoint().unwrap(), bytes);
    let Outcome::Finished(report) = sim.advance(5000, Tick(u64::MAX)).unwrap() else {
        panic!()
    };
    let Outcome::Finished(resumed) = restored.advance(5000, Tick(u64::MAX)).unwrap() else {
        panic!()
    };
    assert_eq!(report, resumed);
    let drained: Value = serde_json::from_str(&report).unwrap();
    drained
}

#[test]
fn out_of_order_pauses_during_trap_store_and_stage_waits() {
    for (words, options, addr, offset) in [
        (
            vec![
                0x11000093, 0x30509073, 0, 0x13, 0x20000093, 0x02a00193, 0x0030b023,
            ],
            json!({"trap_latency":8,"fetch_buffer_bytes":4}),
            0x108,
            3,
        ),
        (
            vec![0xfe213c23, 0x0000100f, 0x20000093, 0x02a00193, 0x0030b023],
            json!({}),
            0x138,
            1,
        ),
        (
            vec![0x13, 0x20000093, 0x02a00193, 0x0030b023],
            json!({"rename_to_iew_delay":8}),
            0x100,
            2,
        ),
    ] {
        let mut board = cpu_board(&words);
        board["nodes"][0]["cycle"] = json!(1);
        board["nodes"][0]["out_of_order"] = minimal_ooo(options);
        board["nodes"][0]["machine_mode"] = json!(true);
        let result = run_board(&board, 5000);
        assert_eq!(result["exit_code"], 42);
        let request = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|t| t["addr"] == addr && t["state"] == "delivered")
            .unwrap();
        let response = request["delivered_at"].as_u64().unwrap();
        let anchor = if addr == 0x138 {
            let sent = request["accepted_at"].as_u64().unwrap();
            assert!(sent + offset < response);
            assert!(result["commits"][0]["at"].as_u64().unwrap() <= sent);
            sent
        } else {
            response
        };
        let drained = drain_and_resume(&board, anchor + offset, |stats| match addr {
            0x108 => assert!((1..8).contains(&stats["ooo.trap_wait_cycles"].as_u64().unwrap())),
            0x138 => {
                assert_eq!(stats["ooo.store_writes_sent"], 1);
                assert_eq!(stats["ooo.store_writes_completed"], 0);
            }
            0x100 => {
                assert!(stats["ooo.dispatched"].as_u64().unwrap() > 0);
                assert_eq!(stats["ooo.iew_dispatched"], 0);
            }
            _ => unreachable!(),
        });
        assert_eq!(drained["exit_code"], 42);
        if addr == 0x108 {
            assert_eq!(drained["layers"]["cpu/core"]["ooo.trap_wait_cycles"], 8);
        }
    }
}

#[test]
fn out_of_order_drains_backpressure_and_pending_atomic_authorization() {
    for atomic in [false, true] {
        let op = if atomic { 0x0000a32f } else { 0x0000b303 };
        let mut board = ooo_ram_board(&[
            0x30000093, op, 0x00130313, 0x00130313, 0x00130313, 0x00130313, 0x13, 0x13, 0x20000193,
            0x0061b023,
        ]);
        board["nodes"][0]["cycle"] = json!(1);
        board["nodes"][0]["out_of_order"] = minimal_ooo(json!({
            "fetch_width":4,"fetch_depth":6,"decode_width":2,"rename_width":2,
            "issue_queue_entries":1,"commit_to_iew_delay":12,"issue_to_execute_delay":1
        }));
        let drained = drain_and_resume(&board, 9, |stats| {
            assert!(stats["ooo.decode_blocked_cycles"].as_u64().unwrap() > 0);
            assert_eq!(stats["ooo.committed"], 1);
            assert_eq!(stats["ooo.issued"], if atomic { 1 } else { 2 });
        });
        assert_eq!(drained["exit_code"], 4);
        assert_eq!(drained["stats"]["committed"], 10);
        let data: Vec<_> = drained["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["addr"] == 0x300)
            .collect();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["kind"], if atomic { "atomic" } else { "read" });
    }
}

#[test]
fn out_of_order_drains_issued_and_commit_ready_loads() {
    let mut board = ooo_ram_board(&[0x30003183, 0x02a18193, 0x20000093, 0x0030b023]);
    board["nodes"][0]["cycle"] = json!(1);
    board["nodes"][2]["latency"] = json!(80);
    board["nodes"][0]["out_of_order"] = minimal_ooo(json!({
        "fetch_buffer_bytes":4,"issue_to_execute_delay":4,"iew_to_commit_delay":3
    }));
    let result = run_board(&board, 5000);
    let tx = result["transactions"].as_array().unwrap();
    let fetch = tx[0]["delivered_at"].as_u64().unwrap();
    let load = tx
        .iter()
        .find(|t| t["kind"] == "read" && t["addr"] == 0x300)
        .unwrap();
    let ready = load["delivered_at"].as_u64().unwrap() + 3;
    assert_eq!(result["commits"][0]["at"], ready + 1);
    for (pause, completed) in [(fetch + 2, 0), (ready, 1)] {
        let drained = drain_and_resume(&board, pause, |stats| {
            assert!(stats["ooo.issued"].as_u64().unwrap() > 0);
            assert_eq!(stats["ooo.loads_sent"], completed);
            assert_eq!(stats["ooo.loads_completed"], completed);
            assert_eq!(stats["ooo.committed"], 0);
        });
        assert_eq!(drained["exit_code"], 42);
        assert_eq!(drained["layers"]["cpu/core"]["ooo.loads_completed"], 1);
    }
}

#[test]
fn out_of_order_drains_inflight_instruction_sync() {
    let mut board = split_l1_board(&[0x0000100f, 0x20000093, 0x02a00193, 0x0030b023], false);
    board["nodes"][0]["out_of_order"] = json!({});
    let result = run_board(&board, 5000);
    let at = result["commits"][0]["at"].as_u64().unwrap() - 2;
    let drained = drain_and_resume(&board, at, |stats| {
        assert_eq!(stats["instruction_syncs"], 1);
        assert_eq!(stats["instruction_sync_completed"], 0);
    });
    assert_eq!(drained["exit_code"], 42);
    assert_eq!(
        drained["layers"]["cpu/core"]["instruction_sync_completed"],
        1
    );
}

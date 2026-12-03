use super::*;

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

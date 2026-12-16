use super::*;

fn transaction(result: &Value, id: u64) -> &Value {
    result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tx| tx["id"] == id)
        .unwrap()
}

#[test]
fn a_full_mshr_does_not_consume_tag_bandwidth_on_unrelated_hits() {
    let board = cache_traffic(
        vec![
            read(0, 0),
            read(20, 8),
            read(22, 16),
            read(24, 0),
            read(26, 0),
        ],
        json!({"sets":4,"demand_slots":4,"mshrs":1,"tag_ports":{"ports":1,"issue_interval":2}}),
    );
    let result = run_board(&board, 200);
    assert_eq!(transaction(&result, 3)["completed_at"], 25);
    assert_eq!(transaction(&result, 4)["completed_at"], 27);
    assert_eq!(transaction(&result, 2)["completed_at"], 42);
    assert_eq!(result["caches"]["cache"]["mshr_full"], 1);
    assert_eq!(result["caches"]["cache"]["tag_accesses"], 6);
    assert_eq!(result["drain_complete"], true);
}

#[test]
fn retries_competing_for_one_mshr_recheck_capacity_after_tag_issue() {
    let board = cache_traffic(
        vec![read(0, 0), read(1, 8), read(2, 16), read(3, 0)],
        json!({"sets":4,"demand_slots":4,"mshrs":1,"targets_per_mshr":2,
               "tag_ports":{"ports":1,"issue_interval":1}}),
    );
    let result = run_board(&board, 200);
    assert_eq!(result["caches"]["cache"]["merged"], 1);
    assert_eq!(result["caches"]["cache"]["mshr_full"], 3);
    assert_eq!(result["caches"]["cache"]["tag_accesses"], 7);
    assert_eq!(transaction(&result, 1)["completed_at"], 22);
    assert_eq!(transaction(&result, 2)["completed_at"], 33);
    assert_eq!(result["drain_complete"], true);
}

#[test]
fn a_full_target_list_keeps_younger_same_line_requests_in_order() {
    let board = cache_traffic(
        vec![
            read(0, 0),
            read(20, 8),
            write(21, 8, 65),
            read(22, 8),
            read(23, 0),
            read(24, 0),
        ],
        json!({"sets":2,"demand_slots":5,"targets_per_mshr":1,"tag_ports":{"ports":1,"issue_interval":1}}),
    );
    let result = run_board(&board, 200);
    let cache = &result["caches"]["cache"];
    assert_eq!(cache["target_list_full"], 1);
    assert_eq!(cache["tag_accesses"], 8);
    let read_back = transaction(&result, 3);
    assert_eq!(read_back["data"], json!([65]));
    assert_eq!(read_back["completed_at"], 33);
    assert_eq!(result["drain_complete"], true);
}

#[test]
fn replacement_waits_for_the_reserved_way_or_writeback_without_reprobing() {
    for dirty in [false, true] {
        let initial = if dirty { write(0, 0, 65) } else { read(0, 0) };
        let board = cache_traffic(
            vec![initial, read(1, 8), read(20, 16), read(21, 0), read(22, 8)],
            json!({"sets":2,"demand_slots":3,"mshrs":2,"tag_ports":{"ports":1,"issue_interval":1}}),
        );
        let result = run_board(&board, 200);
        let cache = &result["caches"]["cache"];
        assert_eq!(cache["tag_accesses"], 6);
        assert_eq!(cache["writeback_conflicts"], u64::from(dirty));
        assert_eq!(cache["reserved_way_stalls"], u64::from(!dirty));
        assert_eq!(
            transaction(&result, 3)["data"],
            json!([if dirty { 65 } else { 0 }])
        );
        assert_eq!(result["drain_complete"], true);
    }
}

#[test]
fn same_tick_data_ports_preserve_the_order_of_a_queued_and_an_immediate_hit() {
    for (first, second, read_id, expected, write_expected) in [
        (write(11, 0, 65), read(11, 0), 2, 65, 12),
        (read(11, 0), write(11, 0, 65), 1, 0, 14),
    ] {
        let board = cache_traffic(
            vec![read(0, 0), first, second, read(20, 0)],
            json!({"demand_slots":2,"tag_ports":{"ports":1,"issue_interval":2},
                   "data_ports":{"ports":2,"issue_interval":3}}),
        );
        let result = run_board(&board, 100);
        let write_id = if read_id == 2 { 1 } else { 2 };
        assert_eq!(
            transaction(&result, write_id)["completed_at"],
            write_expected
        );
        assert_eq!(transaction(&result, read_id)["completed_at"], 14);
        assert_eq!(transaction(&result, read_id)["data"], json!([expected]));
        assert_eq!(transaction(&result, 3)["data"], json!([65]));
        assert_eq!(result["drain_complete"], true);
    }
}

#[test]
fn tag_and_data_latency_are_separate_and_misses_do_not_read_data_before_fill() {
    let board = cache_traffic(vec![read(0, 0), read(30, 0)], json!({"data_latency":2}));
    let result = run_board(&board, 200);
    assert_eq!(result["transactions"][0]["completed_at"], 15);
    assert_eq!(result["transactions"][1]["completed_at"], 33);
    assert_eq!(result["cache_transfers"][0]["accepted_at"], 1);
    assert_eq!(result["caches"]["cache"]["tag_accesses"], 2);
    assert_eq!(result["caches"]["cache"]["data_accesses"], 3);
}

#[test]
fn tag_ports_and_data_ports_bound_independent_hits() {
    for (tags, data, expected) in [
        (1, 2, vec![33, 36, 39]),
        (2, 1, vec![33, 36, 39]),
        (2, 2, vec![33, 33, 36]),
    ] {
        let board = cache_traffic(
            vec![read(0, 0), read(30, 0), read(30, 0), read(30, 0)],
            json!({"data_latency":2,"demand_slots":3,
            "tag_ports":{"ports":tags,"issue_interval":3},"data_ports":{"ports":data,"issue_interval":3}}),
        );
        let result = run_board(&board, 300);
        let times: Vec<_> = result["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
            .map(|tx| tx["completed_at"].as_u64().unwrap())
            .collect();
        assert_eq!(times, expected);
    }
}

#[test]
fn pending_data_access_pins_way_and_store_is_visible_in_order() {
    let board = cache_traffic(
        vec![read(0, 0), write(30, 0, 77), read(30, 8), read(30, 0)],
        json!({"data_latency":4,"demand_slots":4,"mshrs":2,
        "tag_ports":{"ports":2,"issue_interval":1},"data_ports":{"ports":1,"issue_interval":3},"observe":[0]}),
    );
    let result = run_board(&board, 500);
    assert_eq!(transaction(&result, 1)["completed_at"], 31);
    let read_back = transaction(&result, 3);
    assert_eq!(read_back["data"], json!([77]));
    assert_eq!(result["observations"]["cache"], json!([[0, 77, 77]]));
    assert!(
        result["caches"]["cache"]["reserved_way_stalls"]
            .as_u64()
            .unwrap()
            > 0
    );
}

#[test]
fn array_ports_validate_positive_counts_and_intervals() {
    for field in ["ports", "issue_interval"] {
        for array in ["tag_ports", "data_ports"] {
            let mut board = cache_traffic(vec![read(0, 0)], json!({}));
            board["nodes"][1]["config"][array] = json!({"ports":1,"issue_interval":1});
            board["nodes"][1]["config"][array][field] = json!(0);
            assert!(validate(&board.to_string()).is_err());
        }
    }
}

#[test]
fn fills_and_hits_compete_for_the_same_data_ports() {
    let board = cache_traffic(
        vec![read(0, 0), read(20, 8), read(30, 0)],
        json!({"sets":2,"data_latency":2,"demand_slots":3,"mshrs":2,
        "data_ports":{"ports":1,"issue_interval":5}}),
    );
    let result = run_board(&board, 300);
    let times: Vec<_> = result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tx| {
            (
                tx["id"].as_u64().unwrap(),
                tx["completed_at"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(times, vec![(0, 18), (2, 38), (1, 43)]);
    assert_eq!(result["caches"]["cache"]["data_accesses"], 5);
    assert_eq!(result["caches"]["cache"]["data_wait_ticks"], 16);
}

#[test]
fn fill_merged_stores_and_reads_use_data_ports_in_acceptance_order() {
    let board = cache_traffic(
        vec![write(0, 0, 65), read(0, 0), write(0, 0, 66), read(0, 0)],
        json!({"data_latency":2,"demand_slots":4,"targets_per_mshr":4,
        "tag_ports":{"ports":1,"issue_interval":1},"data_ports":{"ports":1,"issue_interval":3}}),
    );
    let result = run_board(&board, 300);
    assert_eq!(result["transactions"][1]["data"], json!([65]));
    assert_eq!(result["transactions"][3]["data"], json!([66]));
    let times: Vec<_> = result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tx| tx["completed_at"].as_u64().unwrap())
        .collect();
    assert_eq!(times, vec![16, 19, 22, 25]);
    assert_eq!(result["caches"]["cache"]["data_accesses"], 5);
}

#[test]
fn array_accesses_drain_after_exit_without_losing_dirty_writeback() {
    let mut board = cache_traffic(
        vec![write(0, 0, 77), read(20, 8)],
        json!({"data_latency":2,"observe":[0],
        "tag_ports":{"ports":1,"issue_interval":1},"data_ports":{"ports":1,"issue_interval":3}}),
    );
    board["nodes"].as_array_mut().unwrap().extend([
        json!({"kind":"interconnect","name":"bus","inputs":2,"priority":[0,1],"capacity":4,
            "ranges":[{"start":0,"size_bytes":128},{"start":128,"size_bytes":1}]}),
        traffic("stop", vec![write(25, 128, 0)]),
        json!({"kind":"exit","name":"exit","addr":128,"width_bytes":1}),
    ]);
    board["connections"] = json!([
        edge(0, 0, 1, 0),
        edge(1, 0, 3, 0),
        edge(3, 0, 2, 0),
        edge(4, 0, 3, 1),
        edge(3, 1, 5, 0)
    ]);
    let result = run_board(&board, 300);
    assert_eq!(result["measurement_end"], 26);
    assert_eq!(result["final_tick"], 36);
    assert_eq!(result["drain_complete"], true);
    assert_eq!(result["observations"]["cache"], json!([[0, 77, 77]]));
}

#[test]
fn target_list_retry_cannot_overtake_a_merged_store() {
    for data_latency in [0, 2] {
        let board = cache_traffic(
            vec![read(0, 0), write(0, 0, 65), read(0, 0)],
            json!({"demand_slots":3,"targets_per_mshr":2,"data_latency":data_latency}),
        );
        let result = run_board(&board, 200);
        let read_back = transaction(&result, 2);
        assert_eq!(read_back["data"], json!([65]));
    }
}

#[test]
fn tag_fault_releases_ordering_for_mmio_without_using_array_ports() {
    let mut bad = read(0, 1);
    bad["size_bytes"] = json!(2);
    let mut board = cache_traffic(
        vec![bad.clone(), bad, read(0, 128)],
        json!({"demand_slots":3,
        "tag_ports":{"ports":1,"issue_interval":10},"data_latency":100,"data_ports":{"ports":1,"issue_interval":100}}),
    );
    board["nodes"].as_array_mut().unwrap().extend([
        json!({"kind":"interconnect","name":"bus","inputs":1,"priority":[0],"capacity":3,
            "ranges":[{"start":0,"size_bytes":128},{"start":128,"size_bytes":8}]}),
        json!({"kind":"simple_uart","name":"uart","addr":128,"size_bytes":8,"latency":1}),
    ]);
    board["connections"] = json!([
        edge(0, 0, 1, 0),
        edge(1, 0, 3, 0),
        edge(3, 0, 2, 0),
        edge(3, 1, 4, 0)
    ]);
    let result = run_board(&board, 200);
    assert_eq!(result["final_tick"], 12);
    assert_eq!(result["outstanding"], 0);
    assert_eq!(result["transactions"][2]["fault"], "InvalidMmioAccess");
    assert_eq!(result["caches"]["cache"]["tag_accesses"], 2);
    assert_eq!(result["caches"]["cache"]["data_accesses"], 0);
}

#[test]
fn dirty_fill_and_writeback_share_downstream_capacity_without_delaying_the_hit() {
    for capacity in [1, 2] {
        let mut board = cache_traffic(
            vec![write(0, 0, 77), read(20, 8), read(32, 8), read(34, 0)],
            json!({"observe":[0],"demand_slots":2}),
        );
        board["nodes"][2]["capacity"] = json!(capacity);
        let run = run_board(&board, 300);
        let transfers = run["cache_transfers"].as_array().unwrap();
        let tx = run["transactions"].as_array().unwrap();
        assert_eq!(tx[1]["delivered_at"], 31);
        assert_eq!(tx[2]["delivered_at"], 33);
        assert_eq!(tx[3]["data"], json!([77]));
        assert_eq!(transfers[1]["accepted_at"], 21);
        assert_eq!(
            transfers[2]["accepted_at"],
            if capacity == 1 { 31 } else { 21 }
        );
        assert_eq!(transfers[1]["parent_id"], 1);
        assert_eq!(transfers[2]["parent_id"], 1);
        assert_eq!(run["caches"]["cache"]["writebacks"], 1);
        assert_eq!(run["observations"]["cache"], json!([[0, 77, 77]]));
        assert_eq!(run["outstanding"], 0);
        assert_eq!(run["drain_complete"], true);
    }
}

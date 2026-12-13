use super::*;

fn network(writes: bool, split: bool, hops: usize, ram_bandwidth: bool) -> Value {
    let mut nodes = vec![];
    for (index, bytes) in [32, 64].into_iter().enumerate() {
        let address = if split { index * 128 } else { 0 };
        let operation = if writes {
            json!({"kind":"write","at":0,"addr":address,"data":vec![index as u8 + 1; bytes]})
        } else {
            json!({"kind":"read","at":0,"addr":address,"size_bytes":bytes})
        };
        nodes.push(traffic(&format!("source{index}"), vec![operation]));
    }
    let mut edges = vec![edge(0, 0, 2, 0), edge(1, 0, 2, 1)];
    let ranges = if split {
        json!([{"start":0,"size_bytes":128},{"start":128,"size_bytes":128}])
    } else {
        json!([{"start":0,"size_bytes":128}])
    };
    for hop in 0..hops {
        nodes.push(
            json!({"kind":"interconnect","name":format!("bus{hop}"),"inputs":if hop==0 {2} else {1},
            "priority":if hop==0 {vec![0,1]} else {vec![0]},"ranges":ranges,
            "capacity":4,"forward_latency":1,"response_latency":1,
            "bandwidth":{"bytes_per_cycle":16,"period":1}}),
        );
        if hop + 1 < hops {
            edges.push(edge((2 + hop) as u64, 0, (3 + hop) as u64, 0));
        }
    }
    for target in 0..if split { 2 } else { 1 } {
        nodes.push(json!({"kind":"fixed_ram","name":format!("ram{target}"),"size_bytes":128,"latency":10,"capacity":4,
            "bandwidth":if ram_bandwidth {json!({"bytes_per_cycle":8,"period":1})} else {Value::Null}}));
        edges.push(edge(
            (1 + hops) as u64,
            target,
            (2 + hops) as u64 + target,
            0,
        ));
    }
    graph(nodes, edges)
}

fn times(result: &Value) -> Vec<(u64, u64)> {
    result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tx| {
            (
                tx["completed_at"].as_u64().unwrap(),
                tx["delivered_at"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn bandwidth_serializes_same_output_but_not_different_outputs() {
    assert_eq!(
        times(&run_board(&network(true, false, 1, false), 200)),
        [(13, 14), (18, 19)]
    );
    assert_eq!(
        times(&run_board(&network(true, true, 1, false), 200)),
        [(13, 14), (15, 16)]
    );
    assert_eq!(
        times(&run_board(&network(false, false, 1, false), 200)),
        [(11, 14), (12, 17)]
    );
}

#[test]
fn adjacent_links_pipeline_payload_in_both_directions() {
    let one = run_board(&network(true, false, 1, false), 200);
    let two = run_board(&network(true, false, 2, false), 200);
    assert_eq!(times(&one)[0], (13, 14));
    assert_eq!(times(&two)[0], (14, 16));
    let reads = run_board(&network(false, false, 2, false), 200);
    assert_eq!(times(&reads), [(12, 16), (13, 21)]);
}

#[test]
fn ram_bandwidth_uses_read_size_and_keeps_completion_latency_independent() {
    let mut board = network(false, false, 1, true);
    board["nodes"][2]["bandwidth"] = Value::Null;
    assert_eq!(times(&run_board(&board, 200)), [(11, 12), (15, 16)]);
    board["nodes"][3]["issue_interval"] = json!(7);
    assert_eq!(times(&run_board(&board, 200)), [(11, 12), (18, 19)]);
}

#[test]
fn bandwidth_configuration_is_validated_and_snapshotted() {
    let board = network(false, false, 1, true);
    let snapshot: Value = serde_json::from_str(
        super::super::Configuration::build(&board.to_string())
            .unwrap()
            .snapshot(),
    )
    .unwrap();
    assert_eq!(
        snapshot["instances"]["bus0"]["bandwidth"],
        json!({"bytes_per_cycle":16,"period":1})
    );
    for field in ["bytes_per_cycle", "period"] {
        let mut invalid = board.clone();
        invalid["nodes"][2]["bandwidth"][field] = json!(0);
        assert!(validate(&invalid.to_string()).is_err());
    }
}

#[test]
fn bandwidth_waiting_is_bounded_by_transaction_capacity_and_retries() {
    let mut board = network(true, false, 1, false);
    board["nodes"][2]["capacity"] = json!(1);
    board["nodes"][3]["capacity"] = json!(1);
    let result = run_board(&board, 200);
    assert_eq!(times(&result), [(13, 14), (29, 30)]);
    assert_eq!(result["interconnects"]["bus0"]["peak_occupied"], 1);
    assert!(result["stats"]["retries"].as_u64().unwrap() > 0);
    assert_eq!(result["outstanding"], 0);
}

#[test]
fn request_and_response_layers_are_independent() {
    let mut board = network(false, false, 1, false);
    board["nodes"][0]["operations"][0]["size_bytes"] = json!(64);
    board["nodes"][1]["operations"] = json!([{"kind":"write","at":11,"addr":0,"data":vec![7;32]}]);
    assert_eq!(times(&run_board(&board, 200)), [(11, 16), (24, 25)]);
}

#[test]
fn heterogeneous_links_align_headers_and_take_the_slowest_payload() {
    for (writes, expected) in [
        (true, vec![(26, 29), (53, 56)]),
        (false, vec![(14, 29), (17, 56)]),
    ] {
        let mut board = network(writes, false, 2, false);
        board["nodes"][3]["bandwidth"] = json!({"bytes_per_cycle":8,"period":3});
        assert_eq!(times(&run_board(&board, 200)), expected);
    }
}

#[test]
fn only_faults_that_reach_a_target_count_as_forwarded() {
    for capacity in [Value::Null, json!(2)] {
        for (address, fault, forwarded) in [
            (64, "Unmapped", 0),
            (63, "CrossesRoute", 0),
            (1, "Misaligned", 1),
        ] {
            let board = graph(
                vec![
                    traffic(
                        "source",
                        vec![json!({"kind":"write","at":0,"addr":address,"data":[1,2]})],
                    ),
                    json!({"kind":"interconnect","name":"bus","inputs":1,"priority":[0],
                           "capacity":capacity,"response_latency":3,"ranges":[{"start":0,"size_bytes":64}]}),
                    fix_ram("memory"),
                ],
                vec![edge(0, 0, 1, 0), edge(1, 0, 2, 0)],
            );
            let result = run_board(&board, 100);
            assert_eq!(result["transactions"][0]["fault"], fault);
            assert_eq!(times(&result), [(1, 4)]);
            let bus = &result["interconnects"]["bus"];
            assert_eq!(bus["accepted"], 1);
            assert_eq!(bus["forwarded"], forwarded, "{capacity} {fault}");
            assert_eq!(bus["responses"], 1);
            assert_eq!(bus["request_bytes"], 2);
            assert_eq!(bus["response_bytes"], 0);
            assert_eq!(result["drain_complete"], true);
        }
    }
}

#[test]
fn rejected_write_payload_does_not_delay_fault_response() {
    let mut board = network(true, false, 1, false);
    board["nodes"][0]["operations"][0]["addr"] = json!(120);
    let result = run_board(&board, 200);
    assert_eq!(result["transactions"][0]["fault"], "CrossesRoute");
    assert_eq!(times(&result)[0], (2, 3));
    assert_eq!(result["outstanding"], 0);
}

#[test]
fn drain_finishes_in_flight_writeback_and_fill_with_bandwidth() {
    let mut board = cache_traffic(
        vec![write(0, 0, 77), read(16, 32)],
        json!({"line_bytes":32,"sets":1,"observe":[0]}),
    );
    board["nodes"].as_array_mut().unwrap().extend([
        json!({"kind":"interconnect","name":"bus","inputs":2,"priority":[0,1],
            "ranges":[{"start":0,"size_bytes":128},{"start":128,"size_bytes":1}],"capacity":4,"forward_latency":1,"response_latency":1,
            "bandwidth":{"bytes_per_cycle":16,"period":1}}),
        traffic("stop", vec![write(22,128,0)]),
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
    assert_eq!(result["final_tick"], 32);
    assert_eq!(result["drain_complete"], true);
    assert_eq!(result["observations"]["cache"], json!([[0, 77, 77]]));
}

#[test]
fn extra_mshrs_cannot_exceed_response_link_throughput() {
    for (mshrs, expected) in [
        (1, vec![80, 150, 220, 290]),
        (2, vec![80, 130, 180, 230]),
        (4, vec![80, 130, 180, 230]),
    ] {
        let mut board = cache_traffic(
            (0..4).map(|i| read(0, i * 32)).collect(),
            json!({"line_bytes":32,"sets":4,"demand_slots":4,"mshrs":mshrs}),
        );
        board["nodes"][2]["latency"] = json!(30);
        board["nodes"].as_array_mut().unwrap().push(
            json!({"kind":"interconnect","name":"bus","inputs":1,"priority":[0],
            "ranges":[{"start":0,"size_bytes":128}],"capacity":8,
            "bandwidth":{"bytes_per_cycle":8,"period":10}}),
        );
        board["connections"] = json!([edge(0, 0, 1, 0), edge(1, 0, 3, 0), edge(3, 0, 2, 0)]);
        let result = run_board(&board, 500);
        assert_eq!(
            times(&result)
                .iter()
                .map(|(_, delivered)| *delivered)
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn xbar_separates_busy_layer_wait_from_capacity_retries() {
    let mut board = network(true, false, 1, false);
    let run = run_board(&board, 200);
    let bus = &run["interconnects"]["bus0"];
    assert_eq!(bus["request_wait_ticks"], 3);
    assert_eq!(bus["response_wait_ticks"], 0);
    assert_eq!(bus["rejected"], 0);
    board["nodes"][2]["capacity"] = json!(1);
    let run = run_board(&board, 200);
    let bus = &run["interconnects"]["bus0"];
    assert_eq!(bus["request_wait_ticks"], 0);
    assert_eq!(bus["rejected"], 1);
    assert_eq!(bus["retries"], 1);
}

#[test]
fn sustained_capacity_pressure_rotates_senders_and_counts_each_offer_once() {
    let mut board = two_sources();
    board["nodes"][0]["operations"] = json!([read(0, 0), read(0, 0), read(0, 0)]);
    board["nodes"][1]["operations"] = json!([write(0, 0, 1), write(0, 0, 2), write(0, 0, 3)]);
    board["nodes"][2]["capacity"] = json!(1);
    let run = run_board(&board, 200);
    for (i, tx) in run["transactions"].as_array().unwrap().iter().enumerate() {
        assert_eq!(tx["accepted_at"], i * 10);
        assert_eq!(tx["delivered_at"], (i + 1) * 10);
        if i % 2 == 1 {
            assert_eq!(tx["data"], json!([i / 2 + 1]));
        } else {
            assert_eq!(tx["source"], "writer");
        }
    }
    let bus = &run["interconnects"]["bus"];
    assert_eq!(bus["accepted"], 6);
    assert_eq!(bus["responses"], 6);
    assert_eq!(bus["retries"], bus["rejected"]);
    assert_eq!(bus["capacity_wait_ticks"], 150);
    assert_eq!(bus["request_wait_ticks"], 0);
    assert_eq!(bus["round_trip_ticks"], 60);
}

#[test]
fn downstream_latency_starts_when_the_cache_issues_the_transfer() {
    let prefetch = json!({"sets":4,"mshrs":3,"next_line_prefetch":true,
        "lookup_latency":4,"tag_ports":{"ports":1,"issue_interval":6}});
    for (ops, config, capacity, transfers, wait) in [
        (
            vec![read(0, 64)],
            json!({"size_bytes":64,"bypass_latency":7}),
            1,
            1,
            0,
        ),
        (
            vec![write(0, 0, 1), read(30, 8)],
            json!({"data_latency":3}),
            2,
            3,
            0,
        ),
        (vec![read(0, 0)], prefetch.clone(), 2, 2, 0),
        (vec![read(0, 0)], prefetch, 1, 2, 4),
    ] {
        let mut board = cache_traffic(ops, config);
        board["nodes"][2]["capacity"] = json!(capacity);
        board["nodes"].as_array_mut().unwrap().push(json!({
            "kind":"interconnect","name":"bus","inputs":1,"priority":[0],
            "response_latency":3,"ranges":[{"start":0,"size_bytes":128}]
        }));
        board["connections"] = json!([edge(0, 0, 1, 0), edge(1, 0, 3, 0), edge(3, 0, 2, 0)]);
        let result = run_board(&board, 200);
        let bus = &result["interconnects"]["bus"];
        let ram = &result["layers"]["target/ram.input"];
        assert_eq!(bus["forwarded"], transfers);
        assert_eq!(ram["service_ticks"], 10 * transfers);
        assert_eq!(ram["completion_latency_ticks"], 10 * transfers + wait);
        assert_eq!(bus["round_trip_ticks"], 13 * transfers + wait);
        assert_eq!(result["drain_complete"], true);
    }
}

#[test]
fn downstream_capacity_wait_begins_at_the_local_hop() {
    let mut board = network(false, false, 2, false);
    board["nodes"][3]["capacity"] = json!(1);
    let run = run_board(&board, 200);
    let buses = &run["interconnects"];
    assert_eq!(buses["bus0"]["capacity_wait_ticks"], 0);
    assert_eq!(buses["bus1"]["capacity_wait_ticks"], 11);
    assert_eq!(buses["bus0"]["request_wait_ticks"], 1);
    assert_eq!(buses["bus1"]["request_wait_ticks"], 0);
}

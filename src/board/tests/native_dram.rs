use super::{edge, graph, read, run_board, traffic};
use crate::board::Configuration;
use serde_json::{Value, json};

const TICKS_PER_SECOND: u64 = 1_000_000_000_000;

fn native_board(size_bytes: u64) -> Value {
    graph(
        vec![
            traffic("probe", vec![read(0, 0)]),
            json!({"kind": "native_dram", "name": "memory",
                   "size_bytes": size_bytes, "ticks_per_second": TICKS_PER_SECOND}),
        ],
        vec![edge(0, 0, 1, 0)],
    )
}

#[test]
fn direct_router_counts_a_dram_admission_fault_as_one_forward() {
    let mut board = native_board(65536);
    board["nodes"][0]["operations"][0]["size_bytes"] = json!(65536);
    board["nodes"].as_array_mut().unwrap().push(json!({
        "kind":"interconnect","name":"bus","inputs":1,"priority":[0],
        "ranges":[{"start":0,"size_bytes":65536}]
    }));
    board["connections"] = json!([edge(0, 0, 2, 0), edge(2, 0, 1, 0)]);
    let result = run_board(&board, 100);
    assert_eq!(result["transactions"][0]["fault"], "RequestTooLarge");
    let bus = &result["interconnects"]["bus"];
    assert_eq!(bus["accepted"], 1);
    assert_eq!(bus["forwarded"], 1);
    assert_eq!(bus["responses"], 1);
    assert_eq!(bus["retries"], 0);
    assert_eq!(result["drain_complete"], true);
}

fn small_buffer_ram(size_bytes: u64, read_buffer: usize) -> Value {
    json!({"kind": "native_dram", "name": "memory",
    "size_bytes": size_bytes, "ticks_per_second": TICKS_PER_SECOND,
    "controller": {
        "read_buffer": read_buffer, "write_buffer": 2,
        "write_low_threshold": 1, "write_high_threshold": 1,
        "min_reads_per_switch": 1, "min_writes_per_switch": 1,
        "max_parent_requests": 8,
        "frontend_latency": 10_000, "backend_latency": 10_000
    }})
}

#[test]
fn full_prefetch_target_list_retries_after_native_admission_or_fault() {
    for (buffer, fails) in [(2, true), (4, false)] {
        let mut board = super::cache_traffic(
            vec![read(0, 0), read(4, 256), read(5, 257), read(6, 258)],
            json!({"size_bytes":512,"line_bytes":256,"sets":2,"mshrs":3,
            "targets_per_mshr":2,"demand_slots":4,"next_line_prefetch":true,
            "tag_ports":{"ports":1,"issue_interval":1},"data_latency":2}),
        );
        board["nodes"][2] = small_buffer_ram(512, buffer);
        board["nodes"].as_array_mut().unwrap().push(json!({
            "kind":"interconnect","name":"bus","inputs":1,"priority":[0],
            "capacity":2,"response_latency":10,"ranges":[{"start":0,"size_bytes":512}]
        }));
        board["connections"] = json!([edge(0, 0, 1, 0), edge(1, 0, 3, 0), edge(3, 0, 2, 0)]);
        let run = run_board(&board, 1000);
        let stats = &run["caches"]["cache"];
        assert_eq!(stats["prefetches"], 1);
        assert_eq!(stats["prefetch_merges"], 1);
        assert_eq!(stats["merged"], 2);
        assert_eq!(stats["target_list_full"], 1);
        assert_eq!(stats["responses"], 4);
        assert_eq!(run["outstanding"], 0);
        assert_eq!(run["drain_complete"], true);
        let transfers = run["cache_transfers"].as_array().unwrap();
        assert_eq!(transfers.len(), if fails { 3 } else { 2 });
        let requests = run["transactions"].as_array().unwrap();
        assert_eq!(requests.len(), 4);
        let prefetch = transfers
            .iter()
            .find(|tx| tx["addr"] == 256 && tx["parent_id"] == 0)
            .unwrap();
        for id in [1, 2] {
            assert_eq!(
                requests[id]["merged_into"],
                json!(["cache", prefetch["id"]])
            );
        }
        assert!(requests[3]["merged_into"].is_null());
        let delivered = prefetch["delivered_at"].as_u64().unwrap();
        if fails {
            assert_eq!(stats["data_accesses"], 0);
            let retry = transfers.iter().find(|tx| tx["parent_id"] == 3).unwrap();
            assert_eq!(retry["addr"], 256);
            assert!(retry["accepted_at"].as_u64().unwrap() > delivered);
        } else {
            assert_eq!(stats["hits"], 1);
            assert!(requests[3]["completed_at"].as_u64().unwrap() > delivered);
        }
        for request in requests {
            if fails {
                assert_eq!(request["fault"], "RequestTooLarge");
            } else {
                assert_eq!(request["data"], json!([0]));
            }
        }
    }
}

#[test]
fn cold_read_at_zero_returns_zero_data_and_reference_tick() {
    let result = run_board(&native_board(64), 1_000);
    assert_eq!(result["stop_reason"], "idle");
    assert_eq!(result["final_tick"], 65_812);
    let transactions = result["transactions"].as_array().unwrap();
    assert_eq!(transactions.len(), 1);
    assert_eq!(transactions[0]["addr"], 0);
    assert_eq!(transactions[0]["kind"], "read");
    assert_eq!(transactions[0]["accepted_at"], 0);
    assert_eq!(transactions[0]["data"], json!([0]));
}

#[test]
fn small_write_buffers_retry_capacity_then_finish_before_refresh() {
    let board = graph(
        vec![
            traffic(
                "probe",
                vec![
                    json!({"kind": "write", "at": 0, "addr": 0, "data": vec![0x11; 64]}),
                    json!({"kind": "write", "at": 1, "addr": 0, "data": vec![0x22; 128]}),
                ],
            ),
            small_buffer_ram(128, 2),
        ],
        vec![edge(0, 0, 1, 0)],
    );
    let config = Configuration::build(&board.to_string()).unwrap();
    let continuous = config.run(1000).unwrap();
    let mut session = config.start(true, 1000).unwrap();
    let mut count = 0;
    loop {
        match session.advance(1, crate::clock::Tick(u64::MAX)).unwrap() {
            crate::board::Outcome::Paused { events, .. } => {
                count += 1;
                assert_eq!(events, count);
                assert!(count < 1000);
            }
            crate::board::Outcome::Finished(report) => {
                assert_eq!(report, continuous);
                break;
            }
        }
    }
    let result: Value = serde_json::from_str(&continuous).unwrap();
    assert_eq!(result["stop_reason"], "idle");
    assert_eq!(result["drain_complete"], true);
    assert!(result["final_tick"].as_u64().unwrap() < 7_800_000);
    assert_eq!(result["stats"]["accepted"], 2);
    assert!(result["stats"]["rejected"].as_u64().unwrap() >= 1);
    assert!(result["stats"]["retries"].as_u64().unwrap() >= 1);
    let transactions = result["transactions"].as_array().unwrap();
    assert_eq!(transactions.len(), 2);
    assert!(transactions.iter().all(|tx| tx["kind"] == "write"));
    assert!(
        transactions
            .iter()
            .all(|tx| tx["delivered_at"].as_u64().is_some())
    );
}

#[test]
fn invalid_native_configuration_is_rejected_before_running() {
    let cases = [
        (
            "write_low_threshold",
            json!({
                "read_buffer": 2, "write_buffer": 2,
                "write_low_threshold": 2, "write_high_threshold": 1,
                "min_reads_per_switch": 1, "min_writes_per_switch": 1,
                "max_parent_requests": 8,
                "frontend_latency": 10_000, "backend_latency": 10_000
            }),
        ),
        (
            "read_buffer",
            json!({
                "read_buffer": 0, "write_buffer": 2,
                "write_low_threshold": 1, "write_high_threshold": 1,
                "min_reads_per_switch": 1, "min_writes_per_switch": 1,
                "max_parent_requests": 8,
                "frontend_latency": 10_000, "backend_latency": 10_000
            }),
        ),
        (
            "frontend_latency",
            json!({
                "read_buffer": 2, "write_buffer": 2,
                "write_low_threshold": 1, "write_high_threshold": 1,
                "min_reads_per_switch": 1, "min_writes_per_switch": 1,
                "max_parent_requests": 8,
                "frontend_latency": u64::MAX, "backend_latency": 1
            }),
        ),
    ];
    for (field, controller) in cases {
        let mut board = native_board(64);
        board["nodes"][1]["controller"] = controller;
        assert!(
            Configuration::build(&board.to_string()).is_err(),
            "invalid {field} must fail at build"
        );
    }

    let mut unknown = native_board(64);
    unknown["nodes"][1]["controller"] = json!({
        "read_buffer": 2, "write_buffer": 2,
        "write_low_threshold": 1, "write_high_threshold": 1,
        "min_reads_per_switch": 1, "min_writes_per_switch": 1,
        "max_parent_requests": 8,
        "frontend_latency": 10_000, "backend_latency": 10_000,
        "unknown_field": 1
    });
    let message = Configuration::build(&unknown.to_string())
        .err()
        .unwrap()
        .to_string();
    assert!(message.contains("unknown_field"), "{message}");
    assert!(message.contains("memory"), "{message}");

    let mut inexact = native_board(64);
    inexact["nodes"][1]["ticks_per_second"] = json!(1_000_000_000u64);
    assert!(Configuration::build(&inexact.to_string()).is_err());

    let mismatch = graph(
        vec![
            traffic("probe", vec![read(0, 0)]),
            json!({"kind": "interconnect", "name": "bus", "inputs": 1,
                   "ranges": [{"start": 0, "size_bytes": 64}], "priority": [0]}),
            json!({"kind": "native_dram", "name": "memory",
                   "size_bytes": 128, "ticks_per_second": TICKS_PER_SECOND}),
        ],
        vec![edge(0, 0, 1, 0), edge(1, 0, 2, 0)],
    );
    assert!(
        Configuration::build(&mismatch.to_string())
            .err()
            .unwrap()
            .to_string()
            .contains("range must match memory.input")
    );
}

#[test]
fn high_physical_base_behind_router_decodes_relative_to_the_aperture() {
    let base = 1u64 << 48;
    let board = graph(
        vec![
            traffic("probe", vec![read(0, base)]),
            json!({"kind": "interconnect", "name": "bus", "inputs": 1,
                   "ranges": [{"start": base, "size_bytes": 64}], "priority": [0]}),
            json!({"kind": "native_dram", "name": "memory",
                   "size_bytes": 64, "ticks_per_second": TICKS_PER_SECOND}),
        ],
        vec![edge(0, 0, 1, 0), edge(1, 0, 2, 0)],
    );
    let result = run_board(&board, 1_000);
    assert_eq!(result["stop_reason"], "idle");
    assert_eq!(result["final_tick"], 65_812);
    assert_eq!(result["transactions"][0]["addr"], base);
    assert_eq!(result["transactions"][0]["data"], json!([0]));
}

#[test]
fn repeated_runs_of_one_configuration_start_fresh_and_match() {
    let board = graph(
        vec![
            traffic(
                "probe",
                vec![read(0, 0), super::write(1, 0, 0x5a), read(20_000, 0)],
            ),
            json!({"kind": "native_dram", "name": "memory",
                   "size_bytes": 64, "ticks_per_second": TICKS_PER_SECOND}),
        ],
        vec![edge(0, 0, 1, 0)],
    );
    let config = Configuration::build(&board.to_string()).unwrap();
    let first = config.run(10_000).unwrap();
    let second = config.run(10_000).unwrap();
    assert_eq!(first, second);
    let result: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(result["stop_reason"], "idle");
    assert_eq!(result["drain_complete"], true);
    let transactions = result["transactions"].as_array().unwrap();
    let initial = transactions.iter().find(|tx| tx["id"] == 0).unwrap();
    assert_eq!(initial["kind"], "read");
    assert_eq!(initial["data"], json!([0]));
    let later = transactions.iter().find(|tx| tx["id"] == 2).unwrap();
    assert_eq!(later["kind"], "read");
    assert_eq!(later["data"], json!([0x5a]));
}

#[test]
fn snapshot_expands_effective_controller_defaults_and_scales_latency() {
    let snapshot = |board: &Value| -> Value {
        serde_json::from_str(Configuration::build(&board.to_string()).unwrap().snapshot()).unwrap()
    };

    let default = snapshot(&native_board(64));
    let controller = &default["instances"]["memory"]["controller"];
    assert_eq!(controller["read_buffer"], 64);
    assert_eq!(controller["write_buffer"], 128);
    assert_eq!(controller["write_low_threshold"], 64);
    assert_eq!(controller["write_high_threshold"], 108);
    assert_eq!(controller["min_reads_per_switch"], 16);
    assert_eq!(controller["min_writes_per_switch"], 16);
    assert_eq!(controller["max_parent_requests"], 192);
    assert_eq!(controller["scheduler"], "frfcfs");
    assert_eq!(controller["frontend_latency"], 10_000);
    assert_eq!(controller["backend_latency"], 10_000);
    assert_eq!(
        default["instances"]["memory"]["device"]["timing"]["tck"],
        833
    );

    let mut scaled_board = native_board(64);
    scaled_board["nodes"][1]["ticks_per_second"] = json!(2_000_000_000_000u64);
    let scaled = snapshot(&scaled_board);
    let controller = &scaled["instances"]["memory"]["controller"];
    assert_eq!(controller["frontend_latency"], 20_000);
    assert_eq!(controller["backend_latency"], 20_000);
    assert_eq!(
        scaled["instances"]["memory"]["device"]["ticks_per_second"],
        2_000_000_000_000u64
    );
    assert_eq!(
        scaled["instances"]["memory"]["device"]["timing"]["tck"],
        1_666
    );
    assert_eq!(
        scaled["instances"]["memory"]["device"]["timing"]["t_rcd"],
        28_320
    );
    assert_eq!(scaled["instances"]["memory"]["device"]["aperture_start"], 0);
    assert_eq!(scaled["instances"]["memory"]["device"]["aperture_end"], 64);
    assert_eq!(
        scaled["instances"]["memory"]["device"]["geometry"]["capacity_bytes"],
        8u64 << 30
    );
}

#[test]
fn blocking_and_five_stage_cores_boot_read_write_and_exit_through_native_ram() {
    let words = [
        0x12000193, 0x05a00213, 0x00418023, 0x0001c283, 0x0081c303, 0x20000193, 0x0041b023,
    ];
    for five_stage in [false, true] {
        let board = graph(
            vec![
                json!({"kind": "core", "name": "core", "elf": super::rv64_elf(&words),
                       "stack_pointer": 0x140, "cycle": 1000, "five_stage": five_stage}),
                json!({"kind": "interconnect", "name": "bus", "inputs": 2, "capacity": 2,
                       "ranges": [{"start": 0x100, "size_bytes": 64},
                                  {"start": 0x200, "size_bytes": 8}], "priority": [0, 1]}),
                json!({"kind": "native_dram", "name": "memory",
                       "size_bytes": 64, "ticks_per_second": TICKS_PER_SECOND}),
                json!({"kind": "exit", "name": "shutdown", "addr": 0x200, "width_bytes": 8}),
            ],
            vec![
                edge(0, 0, 1, 0),
                edge(0, 1, 1, 1),
                edge(1, 0, 2, 0),
                edge(1, 1, 3, 0),
            ],
        );
        let result = run_board(&board, 10_000);
        assert_eq!(result["stop_reason"], "exit", "five_stage={five_stage}");
        assert_eq!(result["exit_code"], 0x5a);
        assert_eq!(result["drain_complete"], true);
        let transactions = result["transactions"].as_array().unwrap();
        assert!(
            transactions
                .iter()
                .any(|tx| tx["kind"] == "write" && tx["addr"] == 0x120),
            "five_stage={five_stage}"
        );
        let read = |addr: u64| {
            transactions
                .iter()
                .find(|tx| tx["kind"] == "read" && tx["addr"] == addr)
                .unwrap_or_else(|| panic!("native read at {addr:#x} for five_stage={five_stage}"))
        };
        assert_eq!(read(0x120)["data"], json!([0x5a]));
        assert_eq!(read(0x128)["data"], json!([0]));
    }
}

#[test]
fn cache_hierarchy_reads_and_writes_back_to_native_ram() {
    let mut board = super::cache_traffic(
        vec![
            super::write(0, 0, 0x41),
            read(10, 0),
            read(20, 8),
            read(30, 16),
        ],
        json!({"ways": 2, "mshrs": 2, "demand_slots": 2}),
    );
    board["nodes"][2] = json!({"kind": "native_dram", "name": "ram",
                               "size_bytes": 128, "ticks_per_second": TICKS_PER_SECOND});
    let result = run_board(&board, 10_000);
    assert_eq!(result["stop_reason"], "idle");
    assert_eq!(result["drain_complete"], true);
    let transactions = result["transactions"].as_array().unwrap();
    let data = |id: u64| transactions.iter().find(|tx| tx["id"] == id).unwrap()["data"].clone();
    assert_eq!(data(1), json!([0x41]));
    assert_eq!(data(2), json!([0]));
    assert_eq!(data(3), json!([0]));
    let transfers = result["cache_transfers"].as_array().unwrap();
    assert!(
        transfers
            .iter()
            .any(|tx| tx["kind"] == "write" && tx["addr"] == 0)
    );
    assert!(
        transfers
            .iter()
            .any(|tx| tx["kind"] == "read" && tx["addr"] == 8)
    );
}

#[test]
fn pause_before_delivery_and_between_same_tick_events_preserves_the_entire_report() {
    use crate::board::Outcome;
    use crate::clock::Tick;
    let config = Configuration::build(&native_board(64).to_string()).unwrap();
    let continuous = config.run(1000).unwrap();
    let mut instance = config.start(true, 1000).unwrap();
    assert!(matches!(
        instance.advance(0, Tick(0)).unwrap(),
        Outcome::Paused {
            events: 0,
            tick: Tick(0)
        }
    ));
    assert!(matches!(
        instance.advance(1, Tick(0)).unwrap(),
        Outcome::Paused {
            events: 1,
            tick: Tick(0)
        }
    ));
    assert!(matches!(
        instance.advance(1000, Tick(65811)).unwrap(),
        Outcome::Paused {
            tick: Tick(65811),
            ..
        }
    ));
    assert!(instance.advance(1, Tick(5)).is_err());
    for _ in 0..100 {
        if let Outcome::Finished(result) = instance.advance(1, Tick(65812)).unwrap() {
            assert_eq!(result, continuous);
            assert!(instance.advance(1, Tick(65812)).is_err());
            return;
        }
    }
    panic!("delivery stalled");
}

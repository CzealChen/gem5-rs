use super::{run, validate};
use serde_json::{Value, json};

fn edge(src: u64, out: u64, dst: u64, input: u64) -> Value {
    json!({"source": {"graph_id": 7, "node": src, "port": out},
           "target": {"graph_id": 7, "node": dst, "port": input}})
}

fn graph(nodes: Vec<Value>, connections: Vec<Value>) -> Value {
    json!({"graph_id": 7, "nodes": nodes, "connections": connections})
}

fn run_board(graph: &Value, events: u64) -> Value {
    serde_json::from_str(&run(&graph.to_string(), events).unwrap()).unwrap()
}

fn traffic(name: &str, operations: Vec<Value>) -> Value {
    json!({"kind": "traffic", "name": name, "operations": operations})
}

fn fix_ram(name: &str) -> Value {
    json!({"kind": "fixed_ram", "name": name, "size_bytes": 64, "latency": 10, "capacity": 1})
}

fn read(at: u64, addr: u64) -> Value {
    json!({"kind": "read", "at": at, "addr": addr, "size_bytes": 1})
}

fn write(at: u64, addr: u64, data: u8) -> Value {
    json!({"kind": "write", "at": at, "addr": addr, "data": [data]})
}

fn two_sources() -> Value {
    graph(
        vec![
            traffic("reader", vec![read(0, 0)]),
            traffic("writer", vec![write(0, 0, 65)]),
            json!({"kind": "interconnect", "name": "bus", "inputs": 2,
                   "ranges": [{"start": 0, "size_bytes": 64}], "priority": [1, 0]}),
            fix_ram("memory"),
        ],
        vec![edge(0, 0, 2, 0), edge(1, 0, 2, 1), edge(2, 0, 3, 0)],
    )
}

#[test]
fn ingress_priority_controls_read_visibility_and_backpressure() {
    let board = two_sources();
    validate(&board.to_string()).unwrap();
    let result = run_board(&board, 100);
    assert_eq!(result["stop_reason"], "idle");
    assert_eq!(result["final_tick"], 20);
    let bus = &result["interconnects"]["bus"];
    assert_eq!(bus["accepted"], 2);
    assert_eq!(bus["forwarded"], 2);
    assert_eq!(bus["responses"], 2);
    assert_eq!(bus["rejected"], 1);
    assert_eq!(bus["retries"], 1);
    assert_eq!(
        result["transactions"],
        json!([
            {"parent_id": null, "withdrawn_at": null, "id": 0, "source": "writer", "addr": 0, "kind": "write", "size_bytes": 1,
             "arrived_at": 0, "attempts": [0], "retries": [],
             "state": "delivered", "delivered_at": 10, "accepted_at": 0, "completed_at": 10, "data": null, "fault": null},
            {"parent_id": null, "withdrawn_at": null, "id": 0, "source": "reader", "addr": 0, "kind": "read", "size_bytes": 1,
             "arrived_at": 0, "attempts": [0, 10], "retries": [10],
             "state": "delivered", "delivered_at": 20, "accepted_at": 10, "completed_at": 20, "data": [65], "fault": null},
        ])
    );
    assert_eq!(
        result["stats"],
        json!({"events": 11, "accepted": 2, "rejected": 1, "retries": 1,
                                    "fetches": 0, "reads": 1, "writes": 1, "committed": 0, "timer_interrupts": 0})
    );
    assert_eq!(run_board(&board, 100), result);

    let mut reversed = board;
    reversed["nodes"][2]["priority"] = json!([0, 1]);
    assert_eq!(
        run_board(&reversed, 100)["transactions"][0]["data"],
        json!([0])
    );
}

#[test]
fn separate_banks_overlap_after_the_blocked_port_reopens() {
    let board = graph(
        vec![
            traffic(
                "probe",
                vec![write(3, 0, 42), read(3, 0), write(3, 8, 99), read(4, 8)],
            ),
            json!({"kind": "dual_bank_ram", "name": "memory", "size_bytes": 32, "latency": 5, "bank_bytes": 8}),
        ],
        vec![edge(0, 0, 1, 0)],
    );
    let result = run_board(&board, 100);
    let trace = result["transactions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tx| json!([tx["id"], tx["accepted_at"], tx["completed_at"], tx["data"]]))
        .collect::<Vec<_>>();
    assert_eq!(
        trace,
        vec![
            json!([0, 3, 8, null]),
            json!([1, 8, 13, [42]]),
            json!([2, 8, 13, null]),
            json!([3, 13, 18, [99]])
        ]
    );
    assert_eq!(result["transactions"][1]["attempts"], json!([3, 8]));
    assert_eq!(result["transactions"][2]["attempts"], json!([8]));
    assert_eq!(result["transactions"][3]["attempts"], json!([8, 13]));
    assert_eq!(result["stats"]["rejected"], 2);
    assert_eq!(result["stats"]["retries"], 2);
}

#[test]
fn graph_errors_identify_the_port() {
    let valid = two_sources();
    let cases = [
        (
            vec![edge(0, 0, 2, 0), edge(1, 0, 2, 0), edge(2, 0, 3, 0)],
            "bus.inputs[0] is already connected",
        ),
        (
            vec![edge(0, 0, 2, 0), edge(0, 0, 2, 1), edge(2, 0, 3, 0)],
            "reader.requests is already connected",
        ),
        (
            vec![edge(0, 0, 2, 0), edge(1, 0, 2, 1)],
            "bus.outputs[0] is unconnected",
        ),
        (vec![edge(3, 0, 2, 0)], "memory: invalid output port 0"),
        (vec![edge(0, 0, 1, 0)], "writer: invalid input port 0"),
        (vec![edge(0, 0, 2, 2)], "bus: invalid input port 2"),
        (
            vec![edge(0, 0, 101, 2)],
            "node 101 port 2: unknown instance",
        ),
    ];
    for (connections, expected) in cases {
        let mut board = valid.clone();
        board["connections"] = json!(connections);
        let graph = board.to_string();
        assert!(validate(&graph).unwrap_err().to_string().contains(expected));
        assert!(run(&graph, 100).unwrap_err().to_string().contains(expected));
    }
    let mut cross = valid.clone();
    cross["connections"][0]["source"]["graph_id"] = json!(8);
    assert!(
        validate(&cross.to_string())
            .unwrap_err()
            .to_string()
            .contains("reader.requests belongs to graph 8")
    );

    let mut priority = valid;
    priority["nodes"][2]["priority"] = json!([0, 0]);
    assert!(
        validate(&priority.to_string())
            .unwrap_err()
            .to_string()
            .contains("bus.inputs[0]: duplicate ingress")
    );
}

#[test]
fn router_delivers_requests_to_each_declared_window() {
    let board = graph(
        vec![
            traffic(
                "probe",
                vec![
                    write(0, 192, 88),
                    write(0, 128, 41),
                    read(5, 256),
                    read(11, 128),
                    read(11, 192),
                ],
            ),
            json!({"kind": "interconnect", "name": "bus", "inputs": 1,
                       "ranges": [{"start": 192, "size_bytes": 64}, {"start": 128, "size_bytes": 64}], "priority": [0]}),
            fix_ram("right"),
            fix_ram("left"),
        ],
        vec![edge(0, 0, 1, 0), edge(1, 0, 2, 0), edge(1, 1, 3, 0)],
    );
    let result = run_board(&board, 100);
    assert_eq!(result["transactions"][0]["fault"], "Unmapped");
    assert_eq!(result["transactions"][0]["completed_at"], 6);
    assert_eq!(result["transactions"][3]["data"], json!([41]));
    assert_eq!(result["transactions"][4]["data"], json!([88]));

    let mut overlap = board.clone();
    overlap["nodes"][1]["ranges"][1]["start"] = json!(176);
    assert!(
        validate(&overlap.to_string())
            .unwrap_err()
            .to_string()
            .contains("bus.outputs[1] overlaps bus.outputs[0]")
    );
    let mut mismatch = board;
    mismatch["nodes"][2]["size_bytes"] = json!(128);
    assert!(
        validate(&mismatch.to_string())
            .unwrap_err()
            .to_string()
            .contains("bus.outputs[0] range must match right.input")
    );
}

#[test]
fn disjoint_paths_require_a_shared_router() {
    let board = graph(
        vec![
            traffic("left", vec![]),
            traffic("right", vec![]),
            fix_ram("ram0"),
            fix_ram("ram1"),
        ],
        vec![edge(0, 0, 2, 0), edge(1, 0, 3, 0)],
    );
    assert!(
        validate(&board.to_string())
            .unwrap_err()
            .to_string()
            .contains("left.requests and right.requests")
    );
}

#[test]
fn event_budget_counts_acceptance_before_response_delivery() {
    let board = graph(
        vec![traffic("probe", vec![read(0, 0)]), fix_ram("memory")],
        vec![edge(0, 0, 1, 0)],
    );
    let before = run_board(&board, 5);
    assert_eq!(before["stop_reason"], "event_limit");
    assert_eq!(before["final_tick"], 10);
    assert_eq!(before["stats"]["reads"], 1);
    assert_eq!(before["transactions"][0]["id"], 0);
    assert_eq!(before["transactions"][0]["state"], "completed");
    assert_eq!(before["transactions"][0]["delivered_at"], json!(null));
    let delivered = run_board(&board, 6);
    assert_eq!(delivered["stop_reason"], "idle");
    assert_eq!(delivered["transactions"][0]["data"], json!([0]));
}

#[test]
fn budgets_retain_waiting_and_accepted_requests_without_trace() {
    let board = graph(
        vec![
            traffic("probe", vec![read(0, 0), read(0, 8)]),
            fix_ram("memory"),
        ],
        vec![edge(0, 0, 1, 0)],
    );
    let config = super::Configuration::build(&board.to_string()).unwrap();
    for trace in [false, true] {
        let run: Value =
            serde_json::from_str(&config.run_with_options(100, 5, trace).unwrap()).unwrap();
        assert_eq!(run["outstanding"], 2);
        assert_eq!(run["transactions"][0]["state"], "accepted");
        assert_eq!(run["transactions"][0]["accepted_at"], 0);
        assert_eq!(run["transactions"][0]["completed_at"], Value::Null);
        assert_eq!(run["transactions"][1]["state"], "waiting");
        assert_eq!(run["transactions"][1]["addr"], 8);
    }
}

fn rv64_elf(instructions: &[u32]) -> Vec<u8> {
    let bytes = instructions.len() as u64 * 4;
    let mut elf = vec![0; 120];
    elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    elf[16..18].copy_from_slice(&2u16.to_le_bytes());
    elf[18..20].copy_from_slice(&243u16.to_le_bytes());
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[24..32].copy_from_slice(&0x100u64.to_le_bytes());
    elf[32..40].copy_from_slice(&64u64.to_le_bytes());
    elf[52..54].copy_from_slice(&64u16.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());
    elf[64..68].copy_from_slice(&1u32.to_le_bytes());
    elf[68..72].copy_from_slice(&5u32.to_le_bytes());
    elf[72..80].copy_from_slice(&120u64.to_le_bytes());
    elf[80..88].copy_from_slice(&0x100u64.to_le_bytes());
    elf[96..104].copy_from_slice(&bytes.to_le_bytes());
    elf[104..112].copy_from_slice(&(bytes + 4).to_le_bytes());
    for instruction in instructions {
        elf.extend_from_slice(&instruction.to_le_bytes());
    }
    elf
}

fn cpu_board(instructions: &[u32]) -> Value {
    graph(
        vec![
            json!({"kind": "core", "name": "core", "elf": rv64_elf(instructions), "stack_pointer": 0x140, "cycle": 2}),
            json!({"kind": "interconnect", "name": "bus", "inputs": 2,
                       "ranges": [{"start": 0x100, "size_bytes": 64}, {"start": 0x200, "size_bytes": 8}], "priority": [0,1]}),
            fix_ram("boot"),
            json!({"kind": "exit", "name": "shutdown", "addr": 0x200, "width_bytes": 8}),
        ],
        vec![
            edge(0, 0, 1, 0),
            edge(0, 1, 1, 1),
            edge(1, 0, 2, 0),
            edge(1, 1, 3, 0),
        ],
    )
}

#[test]
fn out_of_order_roi_includes_only_the_work_between_markers() {
    let mut board = cpu_board(&[
        0x00000513,
        crate::m5::Operation::WorkBegin.instruction(),
        0x00100213,
        0x20000193,
        crate::m5::Operation::WorkEnd.instruction(),
        0x0041b023,
    ]);
    board["nodes"][0]["experiment"] = json!({"tick_femtoseconds":1000,"instruction_budget":100});
    board["nodes"][0]["out_of_order"] = json!({});
    let result = run_board(&board, 1000);
    assert_eq!(result["exit_code"], 1);
    assert_eq!(result["layers"]["cpu/core"]["ooo.committed"], 6);
    let region = &result["region_layers"][0]["cpu/core"];
    assert_eq!(region["ooo.committed"], 2);
    assert!(region["ooo.cycles"].as_u64().unwrap() > 0);
    assert_eq!(region["ooo.cycles"], region["ooo.rob_occupancy_cycles"]);
}

#[test]
fn adjacent_csr_instructions_count_each_blocked_edge_once() {
    for (five_stage, total, region) in [(false, 0, 0), (true, 8, 6)] {
        let mut board = cpu_board(&[
            0x34002273,
            0x00000513,
            crate::m5::Operation::WorkBegin.instruction(),
            0x00100193,
            0x34019073,
            0x34002273,
            0x20000193,
            crate::m5::Operation::WorkEnd.instruction(),
            0x0041b023,
        ]);
        board["nodes"][0]["experiment"] =
            json!({"tick_femtoseconds":1000,"instruction_budget":100});
        board["nodes"][0]["machine_mode"] = json!(true);
        board["nodes"][0]["five_stage"] = json!(five_stage);
        board["nodes"][2]["latency"] = json!(1);
        let result = run_board(&board, 1000);
        assert_eq!(result["exit_code"], 1);
        assert_eq!(
            result["layers"]["cpu/core"]["csr_serialization_ticks"],
            total
        );
        assert_eq!(
            result["region_layers"][0]["cpu/core"]["csr_serialization_ticks"],
            region
        );
    }
}

#[test]
fn elf_boot_commits_the_exit_store() {
    // addi x3,x0,512; addi x4,x2,0; sd x4,0(x3).
    let board = cpu_board(&[0x20000193, 0x00010213, 0x0041b023]);
    let result = run_board(&board, 100);
    assert_eq!(result["stop_reason"], "exit");
    assert_eq!(result["exit_code"], 0x140);
    let commits = result["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 3);
    assert_eq!(
        commits[1]["writeback"],
        json!({"register": 4, "value": 0x140})
    );
    assert_eq!(commits[2]["pc"], 0x108);
    assert_eq!(commits[2]["writeback"], Value::Null);
    assert_eq!(
        commits[2]["at"].as_u64().unwrap(),
        result["transactions"][3]["completed_at"]
            .as_u64()
            .unwrap()
            .next_multiple_of(2)
    );
    assert_eq!(result["stats"]["fetches"], 3);
    assert_eq!(result["stats"]["writes"], 1);
}

#[test]
fn executes_load_segment_above_stack_pointer() {
    let mut board = cpu_board(&[0x20000193, 0x0021b023]);
    board["nodes"][0]["stack_pointer"] = json!(0x110);
    let mut elf = rv64_elf(&[0x20000193, 0x0021b023]);
    for field in [24, 80] {
        elf[field..field + 8].copy_from_slice(&0x120u64.to_le_bytes());
    }
    board["nodes"][0]["elf"] = json!(elf);
    let result = run_board(&board, 100);
    assert_eq!(result["exit_code"], 0x110);
}

#[test]
fn core_reports_faulting_pc_and_address() {
    // ld x1,0(x0), with no mapping at zero.
    let result = run_board(&cpu_board(&[0x00003083]), 100);
    assert_eq!(result["stop_reason"], "fault");
    assert_eq!(result["fault"]["pc"], 0x100);
    assert_eq!(result["fault"]["addr"], 0);
    assert_eq!(result["transactions"][1]["fault"], "Unmapped");
}

#[test]
fn period_one_public_core_matches_direct_reference_per_transaction_and_commit() {
    use crate::memory::{Operation, Route, RunLimits, System, Target};
    let words = [
        0x13c00193, 0x00700213, 0x00418023, 0x0001c283, 0x20000193, 0x0001b023,
    ];
    for latency in [1, 3, 7] {
        let mut board = cpu_board(&words);
        board["nodes"][0]["cycle"] = json!(1);
        board["nodes"][2]["latency"] = json!(latency);
        let public = run_board(&board, 1000);
        let mut cpu = crate::cpu::BlockingCore::new(
            0x100,
            0x140,
            crate::clock::CpuClock::new(crate::clock::Tick(1)).unwrap(),
        );
        let mut system = System::new(vec![0]).unwrap();
        system
            .mount(Route {
                base: 0x100,
                target: Target::FixedRam {
                    bandwidth: None,
                    issue_interval: crate::clock::Tick(0),
                    size_bytes: 64,
                    latency,
                    capacity: 1,
                },
            })
            .unwrap();
        system
            .mount(Route {
                base: 0x200,
                target: Target::ExitMmio {
                    width: 8,
                    latency: 1,
                },
            })
            .unwrap();
        system
            .load_ram(
                0x100,
                &words
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .collect::<Vec<_>>(),
            )
            .unwrap();
        system.add_cpu_source(0, 0, &mut cpu).unwrap();
        let direct = system
            .run(RunLimits {
                events: 1000,
                ticks: 1000,
            })
            .unwrap();
        assert_eq!(public["final_tick"], direct.tick);
        assert_eq!(
            public["commits"],
            serde_json::to_value(cpu.commits()).unwrap()
        );
        let transactions = public["transactions"].as_array().unwrap();
        assert_eq!(transactions.len(), direct.transactions.len());
        for (actual, expected) in transactions.iter().zip(&direct.transactions) {
            assert_eq!(actual["id"], expected.request.id);
            assert_eq!(actual["addr"], expected.request.address.0);
            assert_eq!(actual["accepted_at"], json!(expected.accepted_at));
            assert_eq!(actual["completed_at"], json!(expected.completed_at));
            assert_eq!(actual["delivered_at"], json!(expected.delivered_at));
            let kind = match expected.request.operation {
                Operation::Fetch { .. } => "fetch",
                Operation::Read { .. } => "read",
                Operation::PageTableRead => "page_table_read",
                Operation::Write { .. } => "write",
                Operation::Atomic { .. } | Operation::CompareExchange { .. } => "atomic",
            };
            assert_eq!(actual["kind"], kind);
            match &expected.result {
                Some(crate::memory::ResponseResult::ReadData(data)) => {
                    assert_eq!(actual["data"], json!(data.as_slice()))
                }
                Some(crate::memory::ResponseResult::WriteAck) => assert!(actual["data"].is_null()),
                other => panic!("unexpected response {other:?}"),
            }
        }
    }
}

#[test]
fn five_stage_accepts_instruction_and_data_in_the_same_tick() {
    let mut board = cpu_board(&[0x00100093, 0x13813183, 0]);
    board["nodes"][0]["five_stage"] = json!(true);
    board["nodes"][0]["cycle"] = json!(1);
    board["nodes"][2]["capacity"] = json!(2);
    board["nodes"][2]["latency"] = json!(1);
    board["nodes"][0]["elf"] = json!(rv64_elf(&[0x00100093, 0xff813183, 0]));
    let run = run_board(&board, 100);
    let txs = run["transactions"].as_array().unwrap();
    let data = txs.iter().find(|tx| tx["kind"] == "read").unwrap();
    assert_eq!(data["accepted_at"], 4);
    assert!(
        txs.iter()
            .any(|tx| tx["kind"] == "fetch" && tx["accepted_at"] == data["accepted_at"])
    );
}

#[test]
fn five_stage_reports_current_fetch_faults_and_rejects_mmio_fetch() {
    for (word, target, reason) in [
        (0x1000006f, 0x200, "InvalidMmioAccess"),
        (0x2000006f, 0x300, "Unmapped"),
    ] {
        let mut board = cpu_board(&[word]);
        board["nodes"][0]["five_stage"] = json!(true);
        board["nodes"][0]["cycle"] = json!(1);
        board["nodes"][2]["latency"] = json!(1);
        let run = run_board(&board, 100);
        assert_eq!(run["stop_reason"], "fault");
        assert_eq!(run["fault"]["pc"], target);
        assert!(run["fault"]["reason"].as_str().unwrap().contains(reason));
        assert_eq!(run["commits"].as_array().unwrap().len(), 1);
        assert_eq!(run["commits"][0]["pc"], 0x100);
    }
}

#[test]
fn configuration_snapshot_expands_defaults_and_normalizes_connections() {
    let mut board = two_sources();
    let snapshot = |input: &Value| -> Value {
        let built = super::Configuration::build(&input.to_string()).unwrap();
        serde_json::from_str(built.snapshot()).unwrap()
    };
    let expected = snapshot(&board);
    assert_eq!(expected["instances"]["bus"]["priority"], json!([1, 0]));
    assert_eq!(expected["instances"]["bus"]["forward_latency"], 0);
    assert_eq!(
        expected["port_order"],
        json!(["writer.requests", "reader.requests"])
    );
    assert_eq!(
        expected["address_windows"]["memory.input"]["size_bytes"],
        64
    );
    board["nodes"][2]["forward_latency"] = json!(0);
    board["connections"].as_array_mut().unwrap().reverse();
    assert_eq!(snapshot(&board), expected);
}

#[test]
fn configuration_snapshot_rejects_invalid_latency_and_ambiguous_names() {
    let mut board = two_sources();
    for invalid in [json!("10 ns"), json!(-1), json!(0)] {
        board["nodes"][3]["latency"] = invalid;
        assert!(super::Configuration::build(&board.to_string()).is_err());
    }
    board = two_sources();
    board["nodes"][3]["name"] = json!("reader");
    assert!(super::Configuration::build(&board.to_string()).is_err());
}

fn shared_cache_board() -> Value {
    let mut board = two_sources();
    let cache = |name: &str| {
        json!({"kind":"cache","name":name,"config":{
        "start":0,"size_bytes":64,"line_bytes":16,"sets":2,"read_only":false,
        "lookup_latency":2,"install_latency":0,"response_latency":0,"bypass_latency":0,"observe":[]}})
    };
    let nodes = board["nodes"].as_array_mut().unwrap();
    nodes[1] = traffic("peer", vec![read(0, 0)]);
    nodes.extend([cache("first"), cache("second"), cache("shared")]);
    board["connections"] = json!([
        edge(0, 0, 4, 0),
        edge(1, 0, 5, 0),
        edge(4, 0, 2, 0),
        edge(5, 0, 2, 1),
        edge(2, 0, 6, 0),
        edge(6, 0, 3, 0)
    ]);
    board
}

#[test]
fn shared_cache_returns_each_fill_to_its_requester() {
    let board = shared_cache_board();
    let run = run_board(&board, 200);
    assert_eq!(run["final_tick"], 16);
    assert_eq!(run["caches"]["shared"]["misses"], 1);
    assert_eq!(run["caches"]["shared"]["hits"], 1);
    assert_eq!(run["caches"]["shared"]["rejected"], 1);
    assert_eq!(run["transactions"][0]["source"], "peer");
    assert_eq!(run["transactions"][1]["source"], "reader");
}

#[test]
fn lower_eviction_preserves_dirty_upper_data_and_observation() {
    let mut board = shared_cache_board();
    board["nodes"][0]["operations"] = json!([write(0, 0, 77), read(40, 0)]);
    board["nodes"][1]["operations"] = json!([read(20, 32)]);
    board["nodes"][5]["config"]["read_only"] = json!(true);
    board["nodes"][6]["config"]["observe"] = json!([0]);
    let run = run_board(&board, 200);
    assert_eq!(run["transactions"][2]["data"], json!([77]));
    assert_eq!(run["observations"]["shared"], json!([[0, 0, 77]]));
    assert_eq!(run["caches"]["shared"]["misses"], 2);
    board["nodes"][0]["operations"] = json!([write(0, 0, 77), read(40, 32)]);
    let run = run_board(&board, 200);
    assert_eq!(run["caches"]["first"]["writebacks"], 1);
    assert_eq!(run["observations"]["shared"], json!([[0, 0, 77]]));
    assert_eq!(run["caches"]["shared"]["writebacks"], 0);
    board["nodes"][0]["operations"] =
        json!([write(0, 0, 77), read(40, 32), read(80, 0), read(120, 32)]);
    let run = run_board(&board, 300);
    assert_eq!(run["transactions"][3]["data"], json!([77]));
    assert_eq!(run["observations"]["shared"], json!([[0, 77, 77]]));
    let transfers = run["cache_transfers"].as_array().unwrap();
    assert!(
        transfers.iter().any(|t| t["source"] == "shared"
            && t["parent_source"] == "first"
            && t["kind"] == "write")
    );
    board["nodes"][6]["config"]["line_bytes"] = json!(32);
    assert!(
        validate(&board.to_string())
            .unwrap_err()
            .to_string()
            .contains("line size")
    );
}

#[test]
fn cache_hierarchy_bypasses_device_reads_and_writes() {
    let mut board = shared_cache_board();
    board["nodes"][0]["operations"] = json!([write(0, 128, 65), read(20, 133)]);
    board["nodes"][1]["operations"] = json!([]);
    board["nodes"].as_array_mut().unwrap().extend([
        json!({"kind":"interconnect","name":"devices","inputs":1,"priority":[0],"capacity":1,
            "ranges":[{"start":0,"size_bytes":64},{"start":128,"size_bytes":32}]}),
        json!({"kind":"simple_uart","name":"uart","addr":128,"size_bytes":32,"latency":3}),
    ]);
    board["nodes"][2]["capacity"] = json!(2);
    board["nodes"][2]["ranges"][0]["size_bytes"] = json!(160);
    let edges = board["connections"].as_array_mut().unwrap();
    edges.pop();
    edges.extend([edge(6, 0, 7, 0), edge(7, 0, 3, 0), edge(7, 1, 8, 0)]);
    let run = run_board(&board, 200);
    for name in ["first", "shared"] {
        assert_eq!(run["caches"][name]["bypasses"], 2);
        assert_eq!(run["caches"][name]["fill_bytes"], 0);
    }
    assert_eq!(run["console"].as_array().unwrap().len(), 1);
    assert_eq!(run["transactions"][1]["fault"], "InvalidMmioAccess");
}

fn cache_traffic(ops: Vec<Value>, params: Value) -> Value {
    let mut cfg = json!({"start":0,"size_bytes":128,"line_bytes":8,"sets":1,"read_only":false,
        "lookup_latency":1,"response_latency":0,"install_latency":0,"bypass_latency":0,"observe":[]});
    cfg.as_object_mut()
        .unwrap()
        .extend(params.as_object().unwrap().clone());
    graph(
        vec![
            traffic("source", ops),
            json!({"kind":"cache","name":"cache","config":cfg}),
            json!({"kind":"fixed_ram","name":"ram","latency":10,"capacity":4,"size_bytes":128}),
        ],
        vec![edge(0, 0, 1, 0), edge(1, 0, 2, 0)],
    )
}

#[test]
fn lru_updates_on_hits_and_writes_back_the_dirty_victim() {
    let board = cache_traffic(
        vec![
            read(0, 0),
            write(0, 8, 65),
            read(0, 0),
            read(0, 16),
            read(0, 8),
        ],
        json!({"ways":2}),
    );
    let run = run_board(&board, 300);
    let cache = &run["caches"]["cache"];
    assert_eq!(cache["hits"], 1);
    assert_eq!(cache["misses"], 4);
    assert_eq!(cache["writebacks"], 1);
    assert_eq!(run["transactions"][4]["data"], json!([65]));
}

#[test]
fn service_latency_issue_interval_and_capacity_bound_three_grants() {
    let board = graph(
        vec![
            traffic("probe", vec![read(0, 0); 3]),
            json!({"kind":"fixed_ram","name":"memory","size_bytes":64,"latency":10,"capacity":2,"issue_interval":3}),
        ],
        vec![edge(0, 0, 1, 0)],
    );
    let run = run_board(&board, 100);
    for (i, at) in [0, 3, 10].into_iter().enumerate() {
        assert_eq!(run["transactions"][i]["accepted_at"], at);
        assert_eq!(run["transactions"][i]["completed_at"], at + 10);
    }
}

#[test]
fn independent_misses_overlap_and_same_line_requests_merge_in_order() {
    let board = cache_traffic(
        vec![read(0, 0), write(0, 0, 71), read(0, 0), read(0, 8)],
        json!({
        "ways":2,"demand_slots":4,"mshrs":2,"targets_per_mshr":3,"writeback_slots":1}),
    );
    let run = run_board(&board, 200);
    assert_eq!(run["final_tick"], 11);
    assert_eq!(run["caches"]["cache"]["fill_bytes"], 16);
    assert_eq!(run["caches"]["cache"]["merged"], 2);
    assert_eq!(run["transactions"][0]["data"], json!([0]));
    assert_eq!(run["transactions"][2]["data"], json!([71]));
}

#[test]
fn hit_under_miss_and_finite_merge_and_miss_slots() {
    let config = json!({"ways":3,"demand_slots":6,"mshrs":1,"targets_per_mshr":2});
    let board = cache_traffic(
        vec![
            read(0, 0),
            read(12, 8),
            read(12, 8),
            write(12, 8, 90),
            read(12, 8),
            read(12, 16),
            read(13, 0),
        ],
        config,
    );
    let run = run_board(&board, 300);
    let tx = run["transactions"].as_array().unwrap();
    let lookup = |id| tx.iter().find(|t| t["id"] == id).unwrap();
    assert_eq!(lookup(6)["completed_at"], 14);
    assert_eq!(lookup(1)["completed_at"], 23);
    assert_eq!(lookup(4)["data"], json!([90]));
    assert_eq!(lookup(5)["completed_at"], 33);
    let stats = &run["caches"]["cache"];
    assert_eq!(stats["merged"], 1);
    assert!(stats["target_list_full"].as_u64().unwrap() > 0);
    assert!(stats["mshr_full"].as_u64().unwrap() > 0);
}

#[test]
fn rejected_fill_blocks_the_cache_output_but_not_root_admission() {
    let mut board = cache_traffic(
        vec![read(0, 0), read(0, 8), read(0, 16)],
        json!({"ways":3,"mshrs":3,"demand_slots":3}),
    );
    board["nodes"][2] =
        json!({"kind":"dual_bank_ram","name":"ram","latency":10,"size_bytes":128,"bank_bytes":16});
    let run = run_board(&board, 200);
    let tx = run["transactions"].as_array().unwrap();
    assert_eq!(tx.len(), 3);
    assert!(
        tx.iter()
            .all(|t| t["accepted_at"] == 0 && t["attempts"] == json!([0]))
    );
    let fills = run["cache_transfers"].as_array().unwrap();
    assert_eq!(fills.len(), 3);
    let fill = |addr| fills.iter().find(|t| t["addr"] == addr).unwrap();
    assert_eq!(fill(0)["attempts"], json!([1]));
    assert_eq!(fill(8)["attempts"], json!([1, 11]));
    assert_eq!(fill(16)["attempts"], json!([11]));
    assert_eq!(run["caches"]["cache"]["fill_bytes"], 24);
    assert_eq!(tx[0]["completed_at"], 11);
    assert_eq!(tx[1]["completed_at"], 21);
    assert_eq!(tx[2]["completed_at"], 21);
    let mut serial = board;
    serial["nodes"][1]["config"]["mshrs"] = json!(1);
    assert_eq!(run_board(&serial, 200)["final_tick"], 31);
}

#[test]
fn writeback_capacity_and_reserved_addresses_control_retries() {
    let mut board = cache_traffic(
        vec![
            write(0, 0, 65),
            write(0, 8, 66),
            read(12, 16),
            read(12, 24),
            read(13, 0),
            read(13, 8),
        ],
        json!({"sets":2,"ways":1,"mshrs":4,"demand_slots":6,"writeback_slots":1}),
    );
    let one = run_board(&board, 300);
    board["nodes"][1]["config"]["writeback_slots"] = json!(2);
    let two = run_board(&board, 300);
    assert!(one["caches"]["cache"]["writeback_full"].as_u64().unwrap() > 0);
    let completion = |run: &Value, id| {
        run["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tx| tx["id"] == id)
            .unwrap()["completed_at"]
            .as_u64()
            .unwrap()
    };
    assert_eq!((completion(&one, 3), completion(&two, 3)), (33, 23));
    for run in [one, two] {
        let stats = &run["caches"]["cache"];
        assert_eq!(stats["writebacks"], 2);
        assert!(stats["writeback_conflicts"].as_u64().unwrap() > 0);
        let tx = run["transactions"].as_array().unwrap();
        for (id, value) in [(4, 65), (5, 66)] {
            assert_eq!(
                tx.iter().find(|t| t["id"] == id).unwrap()["data"],
                json!([value])
            );
        }
    }
}

#[test]
fn a_reserved_way_cannot_be_reassigned_before_installation() {
    let board = cache_traffic(
        vec![read(0, 0), read(0, 8)],
        json!({"ways":1,"mshrs":2,"demand_slots":2}),
    );
    let run = run_board(&board, 100);
    assert_eq!(run["final_tick"], 21);
    assert_eq!(run["caches"]["cache"]["reserved_way_stalls"], 1);
}

#[test]
fn shared_l2_merges_independent_private_cache_fills() {
    let mut board = shared_cache_board();
    let shared = &mut board["nodes"][6]["config"];
    shared["demand_slots"] = json!(2);
    shared["targets_per_mshr"] = json!(2);
    let run = run_board(&board, 200);
    assert_eq!(run["final_tick"], 14);
    assert_eq!(run["caches"]["shared"]["merged"], 1);
    assert_eq!(run["caches"]["shared"]["fill_bytes"], 16);
    assert_eq!(run["transactions"][0]["source"], "peer");
    assert_eq!(run["transactions"][1]["source"], "reader");
}

#[test]
fn cache_resource_configuration_rejects_zero_and_overflow() {
    for key in [
        "ways",
        "demand_slots",
        "mshrs",
        "targets_per_mshr",
        "writeback_slots",
    ] {
        let board = cache_traffic(vec![], json!({key:0}));
        assert!(validate(&board.to_string()).is_err(), "{key}");
    }
    let board = cache_traffic(vec![], json!({"ways":usize::MAX}));
    assert!(validate(&board.to_string()).is_err());
}

#[test]
fn fixed_ram_issue_interval_overflow_is_reported_before_admission() {
    let board = graph(
        vec![
            traffic("probe", vec![read(1, 0)]),
            json!({"kind":"fixed_ram","name":"ram","size_bytes":8,"latency":1,"capacity":1,"issue_interval":u64::MAX}),
        ],
        vec![edge(0, 0, 1, 0)],
    );
    let error = run(&board.to_string(), 50).unwrap_err();
    assert!(error.to_string().contains("issue tick overflow"));
}

#[test]
fn increasing_resources_preserves_all_hit_and_serial_access_times() {
    let ops = vec![
        read(0, 0),
        write(15, 1, 99),
        read(20, 1),
        read(25, 8),
        read(40, 8),
    ];
    let small = cache_traffic(ops.clone(), json!({"ways":2}));
    let large = cache_traffic(
        ops,
        json!({"ways":2,"demand_slots":4,"mshrs":3,"targets_per_mshr":3,"writeback_slots":2}),
    );
    let first = run_board(&small, 200);
    let second = run_board(&large, 200);
    assert_eq!(first, second);
    assert_eq!(first["transactions"][2]["data"], json!([99]));
    assert_eq!(first["final_tick"], 41);
}

#[test]
fn bounded_retries_preserve_per_address_order_in_a_mixed_burst() {
    let mut expected = [0u8; 128];
    let mut ops = Vec::new();
    let mut reads = Vec::new();
    for id in 0..120 {
        let addr = ((id * 7 + id / 3) % 9) * 8 + id % 2;
        if id % 4 < 2 {
            expected[addr] = id as u8;
            ops.push(write(0, addr as u64, id as u8));
        } else {
            reads.push((id, expected[addr]));
            ops.push(read(0, addr as u64));
        }
    }
    let board = cache_traffic(
        ops,
        json!({"ways":2,"sets":2,"demand_slots":8,"mshrs":3,
        "targets_per_mshr":2,"writeback_slots":1}),
    );
    let run = run_board(&board, 10000);
    assert_eq!(run["stop_reason"], "idle");
    assert_eq!(run["outstanding"], 0);
    let txs = run["transactions"].as_array().unwrap();
    assert_eq!(txs.len(), 120);
    for (id, byte) in reads {
        let tx = txs.iter().find(|tx| tx["id"] == id).unwrap();
        assert_eq!(tx["data"], json!([byte]), "request {id}");
    }
}

#[test]
fn sender_offer_budget_is_independent_of_occupied_receiver_slots() {
    let mut board = cache_traffic(vec![read(0, 0), read(0, 8)], json!({"demand_slots":1}));
    let bus = |name: &str, cap: u64, ret: u64| {
        json!({"kind":"interconnect","name":name,"capacity":cap,"inputs":1,
        "ranges":[{"start":0,"size_bytes":128}],"priority":[0],"response_latency":ret})
    };
    board["nodes"]
        .as_array_mut()
        .unwrap()
        .extend([bus("up", 2, 5), bus("down", 1, 0)]);
    board["connections"] = json!([
        edge(0, 0, 3, 0),
        edge(3, 0, 4, 0),
        edge(4, 0, 1, 0),
        edge(1, 0, 2, 0)
    ]);
    let result = run_board(&board, 200);
    assert_eq!(result["stop_reason"], "idle");
    assert_eq!(result["caches"]["cache"]["rejected"], 1);
    assert_eq!(result["caches"]["cache"]["responses"], 2);
}

mod arrays;
mod bandwidth;
mod checkpoint;
mod native_dram;

mod access;

#[test]
fn next_line_prefetch_uses_real_fills_and_yields_to_demands() {
    let config = json!({"sets":4,"mshrs":3,"next_line_prefetch":true});
    let run = run_board(
        &cache_traffic(vec![read(0, 0), read(20, 8)], config.clone()),
        200,
    );
    let stats = &run["caches"]["cache"];
    assert_eq!(stats["prefetches"], 1);
    assert_eq!(stats["hits"], 1);
    assert_eq!(stats["misses"], 1);
    assert_eq!(stats["fill_bytes"], 16);
    assert_eq!(run["transactions"][1]["completed_at"], 21);
    assert_eq!(run["cache_transfers"].as_array().unwrap().len(), 2);
    assert_eq!(run["outstanding"], 0);
    let merged = run_board(
        &cache_traffic(
            vec![read(0, 0), read(4, 8)],
            json!({"sets":4,"demand_slots":2,"mshrs":3,"next_line_prefetch":true}),
        ),
        200,
    );
    let fill = &merged["cache_transfers"][1];
    assert_eq!(fill["parent_source"], "source");
    assert_eq!(fill["parent_id"], 0);
    assert_eq!(
        merged["transactions"][1]["merged_into"],
        json!(["cache", fill["id"]])
    );
    let last = run_board(&cache_traffic(vec![read(0, 120)], config.clone()), 200);
    assert_eq!(last["caches"]["cache"]["prefetches"], 0);
    let pending = run_board(&cache_traffic(vec![read(0, 0)], config), 200);
    assert_eq!(pending["final_tick"], 12);
    assert_eq!(pending["drain_complete"], true);
    let limited = run_board(
        &cache_traffic(
            vec![read(0, 0)],
            json!({"sets":4,"mshrs":2,"next_line_prefetch":true}),
        ),
        200,
    );
    assert_eq!(limited["caches"]["cache"]["prefetches"], 0);
}

#[test]
fn pending_writeback_leaves_the_prefetch_slot_available() {
    let mut board = cache_traffic(
        vec![write(0, 0, 77), write(20, 32, 88), read(32, 8)],
        json!({"sets":4,"mshrs":3,"next_line_prefetch":true}),
    );
    board["nodes"][2]["capacity"] = json!(1);
    let run = run_board(&board, 200);
    assert_eq!(run["caches"]["cache"]["prefetches"], 1);
    assert_eq!(run["caches"]["cache"]["writebacks"], 1);
    assert_eq!(run["final_tick"], 61);
    assert_eq!(run["drain_complete"], true);
}

#[test]
fn one_ram_slot_drains_a_dirty_replacement_and_its_prefetch() {
    let mut board = cache_traffic(
        vec![write(0, 0, 77), read(20, 16)],
        json!({"sets":2,"mshrs":3,"next_line_prefetch":true,"observe":[0]}),
    );
    board["nodes"][2]["capacity"] = json!(1);
    let run = run_board(&board, 200);
    assert_eq!(run["transactions"][1]["completed_at"], 31);
    assert_eq!(run["caches"]["cache"]["prefetches"], 1);
    assert_eq!(run["caches"]["cache"]["writebacks"], 1);
    assert_eq!(run["observations"]["cache"], json!([[0, 77, 77]]));
    assert_eq!(run["final_tick"], 51);
    assert_eq!(run["outstanding"], 0);
    assert_eq!(run["drain_complete"], true);
}

#[test]
fn exit_drains_a_speculative_fill_without_retiring_a_demand() {
    let mut board = cache_traffic(
        vec![read(0, 0)],
        json!({"sets":4,"mshrs":3,"next_line_prefetch":true}),
    );
    board["nodes"].as_array_mut().unwrap().extend([
        json!({"kind":"interconnect","name":"bus","inputs":2,"priority":[0,1],"ranges":[{"start":0,"size_bytes":128},{"start":128,"size_bytes":1}],"capacity":4}),
        traffic("stop",vec![write(4,128,0)]),
        json!({"kind":"exit","name":"exit","addr":128,"width_bytes":1}),
    ]);
    board["connections"] = json!([
        edge(0, 0, 1, 0),
        edge(1, 0, 3, 0),
        edge(3, 0, 2, 0),
        edge(4, 0, 3, 1),
        edge(3, 1, 5, 0)
    ]);
    let run = run_board(&board, 200);
    assert_eq!(run["stats"]["accepted"], 2);
    assert_eq!(run["caches"]["cache"]["prefetches"], 1);
    assert_eq!(run["final_tick"], 12);
    assert_eq!(run["drain_complete"], true);
    board["nodes"][1]["config"]["lookup_latency"] = json!(8);
    let stopped = run_board(&board, 200);
    assert_eq!(stopped["caches"]["cache"]["prefetches"], 0);
    assert_eq!(stopped["final_tick"], 18);
    board["nodes"][1]["config"]["lookup_latency"] = json!(1);
    board["nodes"][1]["config"]["tag_ports"] = json!({"ports":1,"issue_interval":8});
    let pending = run_board(&board, 200);
    assert_eq!(pending["caches"]["cache"]["tag_accesses"], 2);
    assert_eq!(pending["caches"]["cache"]["prefetches"], 0);
    assert_eq!(pending["cache_transfers"].as_array().unwrap().len(), 1);
    assert_eq!(pending["final_tick"], 11);
    assert_eq!(pending["outstanding"], 0);
    assert_eq!(pending["drain_complete"], true);
}

#[test]
fn prefetch_outcomes_distinguish_first_use_from_merging_and_unused_replacement() {
    for (requests, hits, merges, unused) in [
        (
            vec![read(0, 0), read(20, 8), read(21, 8), write(40, 40, 1)],
            1,
            0,
            0,
        ),
        (
            vec![read(0, 0), read(4, 8), read(5, 8), read(20, 8)],
            0,
            1,
            0,
        ),
        (vec![read(0, 0), write(20, 40, 1)], 0, 0, 1),
        (vec![read(0, 0)], 0, 0, 0),
    ] {
        let board = cache_traffic(
            requests,
            json!({"sets":4,"demand_slots":4,"mshrs":3,
            "targets_per_mshr":3,"next_line_prefetch":true}),
        );
        let run = run_board(&board, 300);
        let stats = &run["caches"]["cache"];
        assert_eq!(stats["prefetches"], 1);
        assert_eq!(stats["prefetch_hits"], hits);
        assert_eq!(stats["prefetch_merges"], merges);
        assert_eq!(stats["prefetch_unused"], unused);
        assert_eq!(run["drain_complete"], true);
    }
}

#[test]
fn out_of_order_core_boots_runs_and_exits_through_ram() {
    let mut board = cpu_board(&[0x20000193, 0x00010213, 0x0041b023]);
    board["nodes"][0]["out_of_order"] = json!({});
    let result = run_board(&board, 1000);
    assert_eq!(result["stop_reason"], "exit", "{result}");
    assert_eq!(result["exit_code"], 0x140);
    assert_eq!(result["drain_complete"], true);
    let commits = result["commits"].as_array().unwrap();
    assert_eq!(commits.len(), 3, "{result}");
    assert_eq!(
        commits[1]["writeback"],
        json!({"register": 4, "value": 0x140})
    );
    assert!(result["stats"]["fetches"].as_u64().unwrap() >= 3);
    assert_eq!(result["stats"]["writes"], 1);
}

#[test]
fn out_of_order_configuration_accepts_sv39_and_rejects_five_stage() {
    let mut board = cpu_board(&[0x00000013]);
    board["nodes"][0]["out_of_order"] = json!({"physical_registers": 32});
    assert!(validate(&board.to_string()).is_err());
    board["nodes"][0]["out_of_order"] = json!({});
    board["nodes"][0]["sv39"] = json!({});
    board["nodes"][0]["machine_mode"] = json!(true);
    validate(&board.to_string()).unwrap();
    board["nodes"][0]["five_stage"] = json!(true);
    let error = validate(&board.to_string()).unwrap_err();
    assert!(error.to_string().contains("OutOfOrderCore"), "{error}");
}

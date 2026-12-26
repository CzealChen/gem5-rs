use super::*;
use crate::board::checkpoint::{decode, encode};
use crate::board::{Configuration, Outcome};
use crate::clock::Tick;
use std::io::{Read, Write};

#[test]
fn restore_blocking_board_after_a_store_in_another_process() {
    let words = [
        0x13000193, 0x05a00213, 0x00418023, 0x0001c283, 0x20000193, 0x0051b023,
    ];
    let mut board = cpu_board(&words);
    board["nodes"][0]["machine_mode"] = json!(true);
    let config = Configuration::build(&board.to_string()).unwrap();
    let input = "GEM5RS_BOARD_CHECKPOINT";
    if let Ok(continuous) = std::env::var(input) {
        let mut data = Vec::new();
        std::io::stdin().read_to_end(&mut data).unwrap();
        let mut restored = config.restore(&data).unwrap();
        assert!(
            matches!(restored.advance(1000, Tick(u64::MAX)).unwrap(), Outcome::Finished(report) if report == continuous)
        );
        return;
    }
    let continuous = config.run(1000).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&continuous).unwrap()["exit_code"],
        90
    );
    let mut instance = config.start(true, 1000).unwrap();
    assert!(instance.checkpoint().is_err());
    instance.advance(2, Tick(u64::MAX)).unwrap();
    assert!(instance.checkpoint().is_err());
    let mut boundaries = 0;
    let data = loop {
        let Outcome::Paused { events, tick } = instance.advance(1, Tick(u64::MAX)).unwrap() else {
            panic!("no checkpoint after store")
        };
        if let Ok(data) = instance.checkpoint() {
            boundaries += 1;
            if boundaries == 4 {
                assert!(events > 0 && tick.0 > 0);
                let mut restored = config.restore(&data).unwrap();
                assert!(
                    matches!(restored.advance(0, tick).unwrap(), Outcome::Paused { events: count, tick: at } if count == events && at == tick)
                );
                assert_eq!(data, restored.checkpoint().unwrap());
                break data;
            }
        }
    };
    assert!(
        matches!(instance.advance(1000, Tick(u64::MAX)).unwrap(), Outcome::Finished(report) if report == continuous)
    );
    assert!(instance.checkpoint().is_err());
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(input, &continuous)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&data).unwrap();
    assert!(child.wait().unwrap().success());
    let mut legacy = data.clone();
    legacy[b"gem5-rs\0".len()] = 1;
    assert!(
        matches!(config.restore(&legacy), Err(err) if err.to_string().contains("unsupported checkpoint format"))
    );
    assert!(config.restore(&data[..data.len() - 1]).is_err());
    let mut corrupt = data.clone();
    let middle = corrupt.len() / 2;
    corrupt[middle] ^= 1;
    assert!(config.restore(&corrupt).is_err());
    board["nodes"][0]["elf"] = json!(rv64_elf(&[0x13]));
    let different = Configuration::build(&board.to_string()).unwrap();
    assert_eq!(config.snapshot(), different.snapshot());
    assert!(different.restore(&data).is_err());
}

#[test]
fn restores_untraced_reservation_between_lr_and_sc() {
    let board = cpu_board(&[
        0x13000193, 0x05a00213, 0x1001b2af, 0x1841b2af, 0x0001b283, 0x20000193, 0x0051b023,
    ]);
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run_with_options(1000, u64::MAX, false).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&expected).unwrap()["exit_code"],
        90
    );
    let mut sim = config.start(false, 1000).unwrap();
    let mut boundaries = 0;
    loop {
        let Outcome::Paused { tick, .. } = sim.advance(1, Tick(u64::MAX)).unwrap() else {
            panic!("missing LR boundary")
        };
        if sim.checkpoint().is_err() {
            continue;
        }
        boundaries += 1;
        if boundaries == 4 {
            let between = Tick(tick.0 + 1);
            assert!(
                matches!(sim.advance(100,between).unwrap(),Outcome::Paused {tick:at,..} if at==between)
            );
            let mut restored = config.restore(&sim.checkpoint().unwrap()).unwrap();
            assert!(restored.advance(1, tick).is_err());
            assert!(
                matches!(restored.advance(1000,Tick(u64::MAX)).unwrap(),Outcome::Finished(report) if report==expected)
            );
            break;
        }
    }
}

fn reject_checkpoint_field(config: &Configuration, saved: &Value, path: &str, value: Value) {
    let mut altered = saved.clone();
    *altered.pointer_mut(path).unwrap() = value;
    let state = serde_json::from_value(altered).unwrap();
    let bytes = encode(&config.identity, &state).unwrap();
    assert!(config.restore(&bytes).is_err(), "{path}");
}

#[test]
fn restore_preserves_locked_pmp_and_rejects_unreachable_translation_controls() {
    let mut board = cpu_board(&[
        0x04c00193, 0x3b019073, 0x09100193, 0x3a019073, 0x00100193, 0x03f19193, 0x18019073,
        0x3a001073, 0x3a002273, 0x20000193, 0x0041b023,
    ]);
    board["nodes"][0]["machine_mode"] = json!(true);
    board["nodes"][0]["sv39"] = json!({});
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run(1000).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&expected).unwrap()["exit_code"],
        0x91
    );
    let saved = verified_checkpoints(&config, &expected)
        .map(|bytes| serde_json::to_value(decode(&config.identity, &bytes).unwrap()).unwrap())
        .find(|saved| saved["cpu"]["arch"]["machine"]["mmu"]["satp"] == 8u64 << 60)
        .expect("checkpoint after enabling Sv39");
    let machine = &saved["cpu"]["arch"]["machine"];
    assert_eq!(machine["pmp"]["config"][0], 0x91);
    assert_eq!(machine["pmp"]["addresses"][0], 0x4c);
    for (path, value) in [
        ("/cpu/arch/machine/mmu/satp", 9u64 << 60),
        ("/cpu/arch/machine/mmu/satp", 1),
        ("/cpu/arch/machine/mmu/menvcfg", 1 << 60),
        ("/cpu/arch/machine/mmu/senvcfg", 1 << 61),
        ("/cpu/arch/machine/pmp/addresses/0", 1 << 54),
        ("/cpu/arch/machine/pmp/addresses/15", u64::MAX),
        ("/cpu/arch/machine/pmp/config/0", 0x92),
        ("/cpu/arch/machine/pmp/config/15", 0x20),
    ] {
        reject_checkpoint_field(&config, &saved, path, json!(value));
    }
}

#[test]
fn restore_rejects_impossible_privileged_and_cpu_control_state() {
    let mut board = cpu_board(&[0x20000193, 0x00010213, 0x0041b023]);
    board["nodes"][0]["machine_mode"] = json!(true);
    board["nodes"][0]["sv39"] = json!({});
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run(1000).unwrap();
    let saved = verified_checkpoints(&config, &expected)
        .map(|bytes| serde_json::to_value(decode(&config.identity, &bytes).unwrap()).unwrap())
        .next()
        .expect("checkpoint with machine state");
    for (path, value) in [
        ("/cpu/arch/pc", json!(1)),
        ("/cpu/arch/machine/status", json!(1u64 << 30)),
        ("/cpu/arch/machine/mie", json!(1 << 2)),
        ("/cpu/arch/machine/software_pending", json!(1 << 3)),
        ("/cpu/arch/machine/device_pending", json!(1 << 1)),
        ("/cpu/arch/machine/mideleg", json!(1 << 3)),
        ("/cpu/arch/machine/medeleg", json!(1 << 10)),
        ("/cpu/arch/machine/mcounteren", json!(8)),
        ("/cpu/arch/machine/scounteren", json!(8)),
        ("/cpu/arch/machine/machine/vector", json!(2)),
        ("/cpu/arch/machine/machine/epc", json!(1)),
        ("/cpu/arch/machine/supervisor/vector", json!(2)),
        ("/cpu/arch/machine/supervisor/epc", json!(1)),
    ] {
        reject_checkpoint_field(&config, &saved, path, value);
    }
}

#[test]
fn restores_busy_bus_and_rejects_impossible_port_state() {
    let mut board = cpu_board(&[0x20000193, 0x00010213, 0x0041b023]);
    board["nodes"][1]["capacity"] = json!(2);
    board["nodes"][1]["bandwidth"] = json!({"bytes_per_cycle":4,"period":13});
    board["nodes"][2]["latency"] = json!(1);
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run(1000).unwrap();
    let mut checkpoints = verified_checkpoints(&config, &expected);
    let bytes = checkpoints.next().unwrap();
    assert_eq!(checkpoints.count(), 2);
    let saved = serde_json::to_value(decode(&config.identity, &bytes).unwrap()).unwrap();
    assert_eq!(saved["tick"], 26);
    assert_eq!(
        saved["transfer_layers"][0]["responses"]["0"]["next_free"],
        39
    );
    for (path, invalid) in [
        ("/routes/256/next_port", json!(2)),
        ("/arbiters/0/0", json!(2)),
        ("/arbiters/0/1/peak_occupied", json!(3)),
        ("/arbiters/0/1/responses", json!(0)),
        (
            "/transfer_layers/0/responses",
            json!({"1":{"next_free":39}}),
        ),
        ("/transfer_layers/0/responses/0/next_free", json!(40)),
        ("/transfer_layers/0/requests/0/next_free", json!(0)),
        ("/transfer_layers/0/requests/0/next_free", json!(40)),
        ("/transfer_layers/0/requests", json!({"3":{"next_free":13}})),
        (
            "/transfer_layers/0/responses",
            json!({"2":{"next_free":39}}),
        ),
        ("/transfer_layers/0/responses", json!({})),
    ] {
        reject_checkpoint_field(&config, &saved, path, invalid);
    }
}

#[test]
fn restores_dirty_cache_hierarchy_and_replacement_order() {
    let mut board = cpu_board(&[
        0x13000193, 0x05a00213, 0x0041b023, 0x0041b423, 0x0001b283, 0xff81b303, 0x0001b283,
        0x20000193, 0x0051b023,
    ]);
    for (name, sets) in [("data", 1), ("shared", 4)] {
        board["nodes"].as_array_mut().unwrap().push(json!({"kind":"cache","name":name,"config":{
            "read_only":false,"start":0x100,"size_bytes":64,"line_bytes":8,"sets":sets,"ways":2,
            "tag_ports":{"ports":1,"issue_interval":30},"data_ports":{"ports":1,"issue_interval":25},
            "lookup_latency":1,"response_latency":1,"bypass_latency":1,"install_latency":1,"observe":[0x130,0x138]}}));
    }
    board["connections"] = json!([
        edge(0, 0, 1, 0),
        edge(0, 1, 4, 0),
        edge(4, 0, 1, 1),
        edge(1, 0, 5, 0),
        edge(5, 0, 2, 0),
        edge(1, 1, 3, 0)
    ]);
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run(2000).unwrap();
    let result: Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(result["exit_code"], 90);
    assert_eq!(result["caches"]["data"]["writebacks"], 1);
    assert_eq!(result["caches"]["data"]["hits"], 2);
    assert_eq!(verified_checkpoints(&config, &expected).count(), 9);
}

fn verified_checkpoints<'a>(
    config: &'a Configuration,
    expected: &'a str,
) -> impl Iterator<Item = Vec<u8>> + 'a {
    let mut sim = config.start(true, 1000).unwrap();
    std::iter::from_fn(move || {
        while let Outcome::Paused { .. } = sim.advance(1, Tick(u64::MAX)).unwrap() {
            let Ok(bytes) = sim.checkpoint() else {
                continue;
            };
            let mut restored = config.restore(&bytes).unwrap();
            assert_eq!(restored.checkpoint().unwrap(), bytes);
            let Outcome::Finished(report) = restored.advance(2000, Tick(u64::MAX)).unwrap() else {
                panic!()
            };
            assert_eq!(report, expected);
            return Some(bytes);
        }
        None
    })
}

fn native_memory(size_bytes: u64) -> Value {
    json!({
        "kind": "native_dram",
        "name": "memory",
        "size_bytes": size_bytes,
        "ticks_per_second": 1_000_000_000_000u64
    })
}

#[test]
fn restores_native_open_row_and_periodic_refresh() {
    let mut board = cpu_board(&[0x13000193, 0x0001b283, 0x20000193, 0x0051b023]);
    board["nodes"][0]["cycle"] = json!(4_000_000);
    board["nodes"][2] = native_memory(64);
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run(2000).unwrap();
    let report: Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(report["exit_code"], 0);
    assert!(report["final_tick"].as_u64().unwrap() > 15_600_000);
    let dram = &report["layers"]["native_dram/memory.input"];
    assert!(dram["refreshes"].as_u64().unwrap() >= 2);
    assert!(dram["row_hits"].as_u64().unwrap() >= 1);
    assert!(verified_checkpoints(&config, &expected).count() >= 4);
}

#[test]
fn segmented_drain_during_refresh_keeps_the_original_target_wake() {
    let mut board = cpu_board(&[0x20000193, 0x0001b023]);
    board["nodes"][0]["cycle"] = json!(3_900_000);
    board["nodes"][2] = native_memory(64);
    let config = Configuration::build(&board.to_string()).unwrap();
    let mut whole = config.start(true, 1000).unwrap();
    let mut stepped = config.start(true, 1000).unwrap();
    let start = Tick(8_000_000);
    for sim in [&mut whole, &mut stepped] {
        assert!(
            matches!(sim.advance(1000, start).unwrap(), Outcome::Paused { tick, .. } if tick == start)
        );
        assert!(sim.checkpoint().is_err());
    }
    let Outcome::Paused { events, tick } = whole.drain(1000).unwrap() else {
        panic!()
    };
    assert!(tick > Tick(8_150_000), "{tick}");
    let Outcome::Paused {
        events: first,
        tick: at,
    } = stepped.drain(1).unwrap()
    else {
        panic!()
    };
    assert!(first < events && at < tick);
    assert!(
        matches!(stepped.advance(0, at).unwrap(), Outcome::Paused { events, tick } if events == first && tick == at)
    );
    let Outcome::Paused {
        events: n,
        tick: end,
    } = stepped.drain(1000).unwrap()
    else {
        panic!()
    };
    assert_eq!((n, end), (events, tick));
    assert_eq!(whole.checkpoint().unwrap(), stepped.checkpoint().unwrap());
    let Outcome::Finished(expected) = whole.advance(1000, Tick(u64::MAX)).unwrap() else {
        panic!()
    };
    assert_eq!(
        serde_json::from_str::<Value>(&expected).unwrap()["exit_code"],
        0
    );
    assert!(
        matches!(stepped.advance(1000, Tick(u64::MAX)).unwrap(), Outcome::Finished(actual) if actual == expected)
    );
}

#[test]
fn restores_five_stage_latches_predictor_and_counters() {
    for (depth, latency, interval, feedback, alu) in [
        (1, 0, 1, 0, 1),
        (4, 0, 1, 0, 1),
        (1, 3, 2, 5, 1),
        (4, 2, 1, 2, 1),
        (4, 0, 1, 0, 3),
    ] {
        let mut board = cpu_board(&[
            0x00600193, 0xfff18193, 0xfe019ee3, 0x13000193, 0x05a00213, 0x0041b023, 0x0001b283,
            0x20000193, 0x0051b023,
        ]);
        board["nodes"][2]["latency"] = json!(1);
        board["nodes"][0]["five_stage"] = json!(true);
        board["nodes"][0]["machine_mode"] = json!(true);
        board["nodes"][0]["pipeline_config"] = json!({
            "fetch_depth":depth, "lookup_cycles":latency, "lookup_interval":interval,
            "feedback_cycles":feedback, "alu_cycles":alu, "btb_entries":8,
            "direction_entries":8, "history_bits":2, "store_capacity":2, "suspend_idle":true
        });
        let config = Configuration::build(&board.to_string()).unwrap();
        let expected = config.run(2000).unwrap();
        let result: Value = serde_json::from_str(&expected).unwrap();
        assert_eq!(result["exit_code"], 90);
        assert_eq!(result["stats"]["committed"], 19);
        assert!(
            verified_checkpoints(&config, &expected).count() >= 2,
            "depth {depth}"
        );
    }
}

#[test]
fn drains_saturated_fetches_before_resuming_the_same_pipeline() {
    let mut board = cpu_board(&[
        0x00600193, 0xfff18193, 0xfe019ee3, 0x13000193, 0x05a00213, 0x0041b023, 0x0001b283,
        0x20000193, 0x0051b023,
    ]);
    board["nodes"][0]["five_stage"] = json!(true);
    board["nodes"][0]["pipeline_config"] =
        json!({"fetch_depth":4,"store_capacity":2,"suspend_idle":true});
    for native in [false, true] {
        if native {
            board["nodes"][0]["cycle"] = json!(1000);
            board["nodes"][2] = native_memory(64);
        }
        let config = Configuration::build(&board.to_string()).unwrap();
        let partial_drain = || {
            let mut sim = config.start(true, 10000).unwrap();
            let Outcome::Paused { events, tick } = sim.advance(24, Tick(u64::MAX)).unwrap() else {
                panic!()
            };
            assert!(sim.checkpoint().is_err());
            assert!(matches!(sim.drain(1).unwrap(),Outcome::Paused {events:n,..} if n==events+1));
            assert!(sim.checkpoint().is_err());
            (sim, events, tick)
        };
        let (mut interrupted, _, _) = partial_drain();
        let Outcome::Finished(report) = interrupted.advance(10000, Tick(u64::MAX)).unwrap() else {
            panic!()
        };
        assert_eq!(report, config.run(10000).unwrap());
        let (mut sim, events, tick) = partial_drain();
        let Outcome::Paused {
            events: n,
            tick: at,
        } = sim.drain(10000).unwrap()
        else {
            panic!()
        };
        assert!(n > events && at > tick);
        let mut restored = config.restore(&sim.checkpoint().unwrap()).unwrap();
        let Outcome::Finished(report) = sim.advance(10000, Tick(u64::MAX)).unwrap() else {
            panic!()
        };
        assert_eq!(
            serde_json::from_str::<Value>(&report).unwrap()["exit_code"],
            90
        );
        assert!(
            matches!(restored.advance(10000,Tick(u64::MAX)).unwrap(), Outcome::Finished(result) if result==report)
        );
    }
}

#[test]
fn rejected_drain_keeps_traffic_session_runnable() {
    let config = Configuration::build(&two_sources().to_string()).unwrap();
    let mut sim = config.start(true, 100).unwrap();
    sim.advance(1, Tick(u64::MAX)).unwrap();
    assert!(sim.drain(100).is_err());
    let expected = config.run(100).unwrap();
    assert!(
        matches!(sim.advance(100,Tick(u64::MAX)).unwrap(),Outcome::Finished(report) if report==expected)
    );
}

fn timer_board(words: &[u32], period: u64) -> Value {
    let mut board = cpu_board(words);
    board["nodes"][0]["machine_mode"] = json!(true);
    board["nodes"].as_array_mut().unwrap().push(
        json!({"kind":"machine_timer","name":"timer","addr":0x300,"latency":2,"clock":{"kind":"simulated","tick_period":period}}),
    );
    board["nodes"][1]["ranges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"start":0x300,"size_bytes":16}));
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(1, 2, 4, 0));
    board["interrupt_connections"] = json!([edge(4, 0, 0, 0)]);
    board
}

const WFI_UNTIL_MAX: [u32; 5] = [0x08000193, 0x3041a073, 0x10500073, 0x20000193, 0x0001b023];

#[test]
fn wfi_last_tick_rejects_unrepresentable_pipeline_sample_count() {
    let mut board = timer_board(&WFI_UNTIL_MAX, 1);
    board["nodes"][0]["five_stage"] = json!(true);
    board["nodes"][0]["cycle"] = json!(1);
    let config = Configuration::build(&board.to_string()).unwrap();
    let last = u64::MAX - 1;
    let result: Value =
        serde_json::from_str(&config.run_with_options(1000, last, true).unwrap()).unwrap();
    assert_eq!(result["layers"]["cpu/core"]["pipeline.edges"], u64::MAX);
    let mut sim = config.start(true, 1000).unwrap();
    assert!(
        matches!(sim.advance(1000, Tick(last)).unwrap(), Outcome::Paused {tick, ..} if tick == Tick(last))
    );
    let mut restored = config.restore(&sim.checkpoint().unwrap()).unwrap();
    for result in [
        config.run(1000).map(|_| ()),
        sim.advance(1000, Tick(u64::MAX)).map(|_| ()),
        restored.advance(1000, Tick(u64::MAX)).map(|_| ()),
    ] {
        let error = result.unwrap_err();
        assert!(
            error.to_string().contains("pipeline edge count overflow"),
            "{error}"
        );
    }
}

#[test]
fn wfi_after_squashed_division_drains_before_stopping_the_clock() {
    let mut words = vec![0x00000863, 0x022140b3, 0x13, 0x13];
    words.extend(WFI_UNTIL_MAX);
    let mut board = timer_board(&words, 1);
    board["nodes"][0]["out_of_order"] = json!({"divide_latency":128});
    board["nodes"][0]["cycle"] = json!(1);
    let config = Configuration::build(&board.to_string()).unwrap();
    let mut sim = config.start(true, 3000).unwrap();
    assert!(matches!(
        sim.advance(3000, Tick(1000)).unwrap(),
        Outcome::Paused {
            tick: Tick(1000),
            ..
        }
    ));
    let saved = sim.checkpoint().unwrap();
    assert_eq!(config.restore(&saved).unwrap().checkpoint().unwrap(), saved);
}

#[test]
fn wfi_beyond_tick_range_preserves_wait_across_checkpoint() {
    for (pipeline, ooo) in [(false, false), (true, false), (false, true)] {
        for (cycle, period) in [(2, 1), (1, 2)] {
            let mut board = timer_board(&WFI_UNTIL_MAX, period);
            board["nodes"][0]["five_stage"] = json!(pipeline);
            if ooo {
                board["nodes"][0]["out_of_order"] = json!({});
            }
            board["nodes"][0]["cycle"] = json!(cycle);
            let config = Configuration::build(&board.to_string()).unwrap();
            let mut sim = config.start(true, 1000).unwrap();
            let Outcome::Paused {
                events,
                tick: Tick(1000),
            } = sim.advance(1000, Tick(1000)).unwrap()
            else {
                panic!("expected WFI pause");
            };
            let saved = sim.checkpoint().unwrap();
            let mut restored = config.restore(&saved).unwrap();
            for instance in [&mut sim, &mut restored] {
                assert!(
                    matches!(instance.advance(1000, Tick(2001)).unwrap(), Outcome::Paused { events: after, tick: Tick(2001) } if after == events)
                );
            }
            assert_eq!(sim.checkpoint().unwrap(), restored.checkpoint().unwrap());
            let error = restored.advance(1000, Tick(u64::MAX)).unwrap_err();
            assert!(
                error.to_string().contains("interrupt wake tick overflow"),
                "{error}"
            );
        }
    }
}

#[test]
fn checkpoint_after_refresh_preserves_same_tick_timer_wake() {
    let refresh_done = Tick(8_150_000);
    let mut board = timer_board(
        &[
            0x30000193, 0x00100213, 0x0041b423, 0x08000293, 0x3042a073, 0x10500073, 0x0001b203,
            0x20000193, 0x0041b023,
        ],
        refresh_done.0,
    );
    board["nodes"][0]["cycle"] = json!(1000);
    board["nodes"][2] = native_memory(64);
    for pipeline in [false, true] {
        board["nodes"][0]["five_stage"] = json!(pipeline);
        let config = Configuration::build(&board.to_string()).unwrap();
        let expected = config.run(5000).unwrap();
        let result: Value = serde_json::from_str(&expected).unwrap();
        assert_eq!(result["exit_code"], 1);
        assert_eq!(result["layers"]["cpu/core"]["wfi_wakeups"], 1);
        assert_eq!(result["layers"]["native_dram/memory.input"]["refreshes"], 1);
        let mut sim = config.start(true, 10000).unwrap();
        let Outcome::Paused {
            events,
            tick: Tick(8_000_000),
        } = sim.advance(5000, Tick(8_000_000)).unwrap()
        else {
            panic!("expected WFI during refresh");
        };
        assert!(sim.checkpoint().is_err());
        assert!(
            matches!(sim.drain(1).unwrap(), Outcome::Paused {events: n, tick} if n == events + 1 && tick == refresh_done)
        );
        let saved = sim.checkpoint().unwrap();
        let mut restored = config.restore(&saved).unwrap();
        for instance in [&mut sim, &mut restored] {
            assert!(
                matches!(instance.drain(1).unwrap(), Outcome::Paused {events: n, tick} if n == events + 1 && tick == refresh_done)
            );
            assert!(
                matches!(instance.advance(1, refresh_done).unwrap(), Outcome::Paused {events: n, tick} if n == events + 2 && tick == refresh_done)
            );
            assert!(
                matches!(instance.advance(5000, Tick(u64::MAX)).unwrap(), Outcome::Finished(report) if report == expected)
            );
        }
    }
}

#[test]
fn resumes_timer_wait_across_refresh_without_repeating_uart_output() {
    let mut board = timer_board(
        &[
            0x30000193, 0x4b000213, 0x0041b423, 0x08000293, 0x3042a073, 0x40000313, 0x04100393,
            0x00730023, 0x10500073, 0x04200393, 0x00730023, 0x0081b203, 0x20000193, 0x0041b023,
        ],
        10000,
    );
    board["nodes"][0]["stack_pointer"] = json!(0x180);
    board["nodes"][1]["ranges"][0]["size_bytes"] = json!(128);
    board["nodes"][2]["size_bytes"] = json!(128);
    board["nodes"][0]["cycle"] = json!(1000);
    board["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"simple_uart","name":"uart","addr":0x400,"size_bytes":32,"latency":3}));
    board["nodes"][1]["ranges"]
        .as_array_mut()
        .unwrap()
        .push(json!({"start":0x400,"size_bytes":32}));
    board["connections"]
        .as_array_mut()
        .unwrap()
        .push(edge(1, 3, 5, 0));
    for native in [false, true] {
        if native {
            board["nodes"][2] = native_memory(128);
        }
        for pipeline in [false, true] {
            board["nodes"][0]["five_stage"] = json!(pipeline);
            let config = Configuration::build(&board.to_string()).unwrap();
            let expected = config.run(5000).unwrap();
            let result: Value = serde_json::from_str(&expected).unwrap();
            assert_eq!(result["exit_code"], 1200);
            assert_eq!(result["console"].as_array().unwrap().len(), 2);
            assert_eq!(result["console"][0]["value"], 65);
            assert_eq!(result["console"][1]["value"], 66);
            assert!(result["console"][0]["at"].as_u64().unwrap() < 5_000_000);
            assert!(result["console"][1]["at"].as_u64().unwrap() >= 12_000_000);
            assert_eq!(result["layers"]["cpu/core"]["wfi_wakeups"], 1);
            if pipeline {
                let counters = &result["layers"]["cpu/core"];
                let last_commit = result["commits"].as_array().unwrap().last().unwrap();
                let edges = last_commit["at"].as_u64().unwrap() / 1000 + 1;
                assert_eq!(counters["pipeline.edges"], edges);
                for stage in ["if", "id", "ex", "mem", "wb"] {
                    let samples = |field| {
                        counters[format!("pipeline.stage.{stage}.{field}")]
                            .as_u64()
                            .unwrap()
                    };
                    assert_eq!(samples("valid") + samples("idle"), edges);
                }
            }
            let mut sim = config.start(true, 10000).unwrap();
            for at in [5_000_000, 10_000_000] {
                assert!(
                    matches!(sim.advance(5000,Tick(at)).unwrap(),Outcome::Paused {tick,..} if tick==Tick(at))
                );
                let saved = sim.checkpoint().unwrap();
                let mut restored = config.restore(&saved).unwrap();
                assert_eq!(restored.checkpoint().unwrap(), saved);
                assert!(
                    matches!(restored.advance(5000,Tick(u64::MAX)).unwrap(),Outcome::Finished(report) if report==expected)
                );
            }
        }
    }
}

#[test]
fn drain_continues_terminal_native_writes_with_the_remaining_event_budget() {
    let mut board = cpu_board(&[0x0021_3023]);
    board["nodes"][0]["stack_pointer"] = json!(0x130);
    board["nodes"][0]["cycle"] = json!(1000);
    board["nodes"][0]["experiment"] = json!({"tick_femtoseconds":1000,"instruction_budget":1});
    board["nodes"][2] = native_memory(64);
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run(1000).unwrap();
    let result: Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(result["stop_reason"], "instruction_limit");
    let end = Tick(result["measurement_end"].as_u64().unwrap());
    assert!(result["final_tick"].as_u64().unwrap() > end.0);
    let mut session = config.start(true, 1000).unwrap();
    let Outcome::Paused { events, tick } = session.advance(1000, end).unwrap() else {
        panic!("expected pending native write")
    };
    assert_eq!(tick, end);
    assert!(session.checkpoint().is_err());
    assert!(
        matches!(session.drain(0).unwrap(), Outcome::Paused {events:n,tick:t} if n==events && t==end)
    );
    assert!(matches!(session.drain(1).unwrap(), Outcome::Paused {events:n,..} if n==events+1));
    assert!(session.checkpoint().is_err());
    assert!(matches!(session.drain(1000).unwrap(), Outcome::Finished(report) if report==expected));

    let limited = config
        .run_with_drain_budget(1000, u64::MAX, true, 1)
        .unwrap();
    let result: Value = serde_json::from_str(&limited).unwrap();
    assert_eq!(result["drain_complete"], false);
    assert_eq!(result["stats"]["events"], events + 1);
    let mut session = config.start(true, 1).unwrap();
    assert!(matches!(
        session.advance(1000, end).unwrap(),
        Outcome::Paused { .. }
    ));
    assert!(matches!(session.drain(1000).unwrap(), Outcome::Finished(report) if report==limited));
}

#[test]
fn restores_out_of_order_core_at_a_drained_boundary() {
    let mut board = cpu_board(&[
        0x00600193, 0xfff18193, 0xfe019ee3, 0x13000193, 0x05a00213, 0x0041b023, 0x0001b283,
        0x20000193, 0x0051b023,
    ]);
    board["nodes"][0]["out_of_order"] = json!({
        "rob_entries": 8, "issue_queue_entries": 8, "physical_registers": 40,
        "issue_width": 2, "commit_width": 2, "btb_entries": 8,
        "direction_entries": 8, "history_bits": 2,
        "fetch_buffer_bytes": 8, "fetch_queue_entries": 2,
        "fetch_to_decode_delay": 1, "decode_to_rename_delay": 1,
        "rename_to_iew_delay": 1, "iew_to_commit_delay": 1,
        "iew_to_fetch_delay": 2, "commit_to_fetch_delay": 2
    });
    board["nodes"][2]["latency"] = json!(1);
    let config = Configuration::build(&board.to_string()).unwrap();
    let expected = config.run(2000).unwrap();
    let result: Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(result["exit_code"], 90, "{result}");
    let mut sim = config.start(true, 1000).unwrap();
    let Outcome::Paused { .. } = sim.advance(8, Tick(u64::MAX)).unwrap() else {
        panic!()
    };
    assert!(sim.checkpoint().is_err());
    let Outcome::Paused { .. } = sim.drain(10000).unwrap() else {
        panic!()
    };
    let bytes = sim.checkpoint().unwrap();
    let mut restored = config.restore(&bytes).unwrap();
    assert_eq!(restored.checkpoint().unwrap(), bytes);
    let Outcome::Finished(actual) = restored.advance(2000, Tick(u64::MAX)).unwrap() else {
        panic!()
    };
    let Outcome::Finished(continued) = sim.advance(2000, Tick(u64::MAX)).unwrap() else {
        panic!()
    };
    assert_eq!(actual, continued);
    let result: Value = serde_json::from_str(&actual).unwrap();
    assert_eq!(result["exit_code"], 90);
}
